//! Lazy `OnceLock` dispatch table for selectable text, text/image/link context menus, pointer
//! selection drags, caret browsing, `Cmd/Ctrl+A/C` selection keys, frozen-selection snapshots, and
//! Linux primary selection (`El::selectable`, `El::selection_group`, `El::caret_browsing`,
//! `El::selection_copy*`, `El::virtual_document_copy`, `El::on_selection_change`,
//! `El::selection_menu*`, `El::keeps_text_selection`, `El::image_menu`, `ImageMenu::new`,
//! `positioned_text`, `El::link`, `El::href`, `Tx::select_text*`, `Tx::offer_primary_selection`,
//! and `EDIT_HOOK`).
//!
//! When an application never uses selectable text, inputs, links, or image menus, Thin LTO folds
//! `SELECTION_HOOK.get()` to `None` and dead-strips `runtime::selection` (including
//! `image_menu.rs`'s `PopupMenu`/`FileDialog`/`Clipboard` roots, `freeze.rs`, caret browsing, and
//! selection paint/copy machinery) automatically with zero feature-flag friction. When the
//! `text-selection` feature is disabled outside unit-test builds, `SELECTION_HOOK` is omitted and
//! `selection()` unconditionally returns `None`.

#![cfg_attr(
    not(any(feature = "text-selection", test)),
    allow(dead_code, unused_imports)
)]

use super::HookSlot;
use crate::KeyEvent;
use crate::el::{SelectRequest, Tx};
use crate::runtime::action::Action;
use crate::runtime::{AppDriver, RuntimeCore, ViewDriver, paint, selectable, types};

/// Dispatch table for selectable text, image/link/selection context menus, pointer drags,
/// caret browsing, selection freezing, and Linux primary selection.
#[allow(clippy::type_complexity)]
#[doc(hidden)] pub struct SelectionHooks {
    #[doc(hidden)] pub open_image_menu_at:
        fn(&mut RuntimeCore, &dyn ViewDriver, &str, f32, f32) -> bool,
    #[doc(hidden)] pub selection_menu:
        fn(&mut RuntimeCore, &dyn ViewDriver, &str, f32, f32, bool) -> bool,
    #[doc(hidden)] pub open_caret_browsing_selection_menu:
        fn(&mut RuntimeCore, &dyn ViewDriver, usize, (f32, f32)) -> bool,
    #[doc(hidden)] pub open_link_menu:
        fn(&mut RuntimeCore, &dyn ViewDriver, &str, usize, f32, f32, Option<(f32, f32)>) -> bool,
    #[doc(hidden)] pub selection_key:
        fn(&mut RuntimeCore, &dyn ViewDriver, &KeyEvent, &mut Tx) -> bool,
    #[doc(hidden)] pub selection_extend_key:
        fn(&mut RuntimeCore, &mut dyn AppDriver, &KeyEvent, &mut Tx) -> bool,
    #[doc(hidden)] pub caret_browse_key:
        fn(&mut RuntimeCore, &mut dyn AppDriver, &KeyEvent, &mut Tx) -> bool,
    #[doc(hidden)] pub set_caret_browse_selection:
        fn(&mut RuntimeCore, &mut dyn AppDriver, &str, String, usize, String, usize) -> bool,
    #[doc(hidden)] pub press_selection_for:
        fn(&mut RuntimeCore, Option<usize>, f32, f32, bool),
    #[doc(hidden)] pub selection_drag: fn(&mut RuntimeCore, f32, f32),
    #[doc(hidden)] pub step_text_drag_move: fn(&mut RuntimeCore, &dyn ViewDriver, f32, f32, bool),
    #[doc(hidden)] pub handoff_text_drag_to_drag_out: fn(&mut RuntimeCore, (f32, f32)) -> bool,
    #[doc(hidden)] pub finish_text_drag_on_release: fn(&mut RuntimeCore, f32, f32) -> bool,
    #[doc(hidden)] pub edge_scroll_moved: fn(&mut RuntimeCore, f32, f32),
    #[doc(hidden)] pub fire_edge_scroll: fn(&mut RuntimeCore),
    #[doc(hidden)] pub paint_selectable_text: fn(
        &mut RuntimeCore,
        &mut paint::state::TextLeaf,
        &[(usize, usize, usize)],
        &[(usize, usize, usize)],
    ),
    #[doc(hidden)] pub apply_frozen_in_flatten: fn(
        &selectable::freeze::FrozenMap,
        &str,
        bool,
        bool,
        bool,
        bool,
        bool,
        bool,
        f32,
        &mut Option<crate::cold::SharedBox<crate::el::TextSpec>>,
    ) -> Option<(Option<Box<types::LivePlaceholder>>, Option<u128>)>,
    #[doc(hidden)] pub apply_frozen_offscreen: fn(
        &crate::El,
        &str,
        &str,
        bool,
        bool,
        &selectable::freeze::FrozenMap,
        &mut [selectable::virtual_selection::OffscreenText],
    ),
    #[doc(hidden)] pub apply_select_request:
        fn(&mut RuntimeCore, &dyn ViewDriver, SelectRequest, bool),
    #[doc(hidden)] pub selection_changes: fn(&mut RuntimeCore, &dyn ViewDriver) -> Vec<Action>,
    #[doc(hidden)] pub drive_pending_caret: fn(&mut RuntimeCore, &mut dyn AppDriver),
    #[doc(hidden)] pub prune_text_selection: fn(&mut RuntimeCore),
    #[doc(hidden)] pub clear_text_selection: fn(&mut RuntimeCore),
    #[doc(hidden)] pub selection_ranges: fn(&RuntimeCore) -> Vec<(usize, usize, usize)>,
    #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub note_primary_selection: fn(&mut RuntimeCore, &mut dyn AppDriver),
    #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub serve_primary: fn(&mut RuntimeCore, &mut dyn AppDriver),
    #[cfg(any(target_os = "ios", target_os = "windows", any(test, feature = "test-helpers")))]
    #[cfg_attr(not(any(target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub can_perform_selection_edit_action:
        fn(&RuntimeCore, crate::runtime::field_menu::EditAction) -> bool,
    #[cfg(any(target_os = "ios", target_os = "windows", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub perform_selection_edit_action:
        fn(&mut RuntimeCore, &mut dyn AppDriver, crate::runtime::field_menu::EditAction) -> bool,
}

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
static SELECTION_HOOK: HookSlot<SelectionHooks> = HookSlot::new();

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
pub(crate) type RawSelectablePaintFn = fn(
    &mut RuntimeCore,
    &mut paint::state::TextLeaf,
    &[(usize, usize, usize)],
    &[(usize, usize, usize)],
);

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
pub(crate) type SortedSelectablePaintFn = fn(
    &mut RuntimeCore,
    &mut paint::state::TextLeaf,
    selectable::SortedSelectionRanges<'_>,
    &[(usize, usize, usize)],
);

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
static SELECTION_PAINT_SORTED_HOOK: HookSlot<(RawSelectablePaintFn, SortedSelectablePaintFn)> =
    HookSlot::new();

/// Registers a sorted-range counterpart paired with `raw` so
/// [`RuntimeCore::paint_selectable_text_sorted`] uses `O(log S)` lookups whenever `raw` is the
/// active `SelectionPaintHooks::paint_selectable_text` callback, without changing `SelectionHooks`
/// or `SelectionPaintHooks`.
#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub fn register_selection_paint_sorted_hook(
    raw: fn(
        &mut RuntimeCore,
        &mut paint::state::TextLeaf,
        &[(usize, usize, usize)],
        &[(usize, usize, usize)],
    ),
    sorted: fn(
        &mut RuntimeCore,
        &mut paint::state::TextLeaf,
        selectable::SortedSelectionRanges<'_>,
        &[(usize, usize, usize)],
    ),
) {
    SELECTION_PAINT_SORTED_HOOK.register((raw, sorted));
}

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
#[inline]
pub(crate) fn resolve_sorted_selectable_paint(
    active_raw: RawSelectablePaintFn,
    pair: Option<(RawSelectablePaintFn, SortedSelectablePaintFn)>,
) -> Option<SortedSelectablePaintFn> {
    let (expected_raw, sorted) = pair?;
    std::ptr::fn_addr_eq(active_raw, expected_raw).then_some(sorted)
}

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
#[cfg(any(target_os = "ios", target_os = "windows", any(test, feature = "test-helpers")))]
fn can_perform_selection_edit_action_impl(
    rt: &RuntimeCore,
    action: crate::runtime::field_menu::EditAction,
) -> bool {
    match action {
        crate::runtime::field_menu::EditAction::Copy => rt.has_nonempty_selection(),
        crate::runtime::field_menu::EditAction::SelectAll => rt.can_select_all_text(),
        _ => false,
    }
}

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
#[cfg(any(target_os = "ios", target_os = "windows", any(test, feature = "test-helpers")))]
fn perform_selection_edit_action_impl(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    action: crate::runtime::field_menu::EditAction,
) -> bool {
    match action {
        crate::runtime::field_menu::EditAction::Copy => {
            if let Some((text, html)) = rt.copy_content(app) {
                let mut tx = rt.transaction(app);
                tx.copy_text_or_html(text, html);
                rt.latch_requests(app, &mut tx);
                true
            } else {
                false
            }
        }
        crate::runtime::field_menu::EditAction::SelectAll => {
            let ok = rt.select_all_key(app);
            if ok {
                rt.commit.dirty = true;
            }
            ok
        }
        _ => false,
    }
}

/// Registers the text-selection and image/link context-menu subsystem hooks on first use.
#[inline]
#[doc(hidden)] pub fn register_selection() {
    #[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
    {
        // Mirror direct registrations into the latch so `el::set_selectable_if_hooked` sees them
        // without depending on `runtime::hooks`. Kept outside `register_selection_cold` so Thin LTO
        // sees no store cycle when selection is unused.
        crate::el::used::USED_SELECTION.store(true, std::sync::atomic::Ordering::Relaxed);
        if SELECTION_HOOK.get().is_some() {
            return;
        }
        register_selection_cold();
    }
}

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
fn paint_selectable_text_dispatch(
    core: &mut RuntimeCore,
    leaf: &mut paint::state::TextLeaf,
    sel_ranges: &[(usize, usize, usize)],
    mark_ranges: &[(usize, usize, usize)],
) {
    (super::paint::selection_paint().paint_selectable_text)(core, leaf, sel_ranges, mark_ranges);
}

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
#[cold]
#[inline(never)]
fn register_selection_cold() {
    rune_core::render_used::mark_layer_isolation();
    crate::runtime::host_hooks::register_clipboard();
    crate::runtime::host_hooks::register_popup_menu();
    // Warm the companion table before publishing `SELECTION_HOOK` when its bootstrap is already
    // installed; dispatch through a wrapper so late registration replaces fallback pointers.
    let _ = super::paint::selection_paint();
    SELECTION_HOOK.register(SelectionHooks {
        open_image_menu_at: RuntimeCore::open_image_menu_at_impl,
        selection_menu: RuntimeCore::selection_menu_impl,
        open_caret_browsing_selection_menu: RuntimeCore::open_caret_browsing_selection_menu_impl,
        open_link_menu: RuntimeCore::open_link_menu_impl,
        selection_key: RuntimeCore::selection_key_impl,
        selection_extend_key: RuntimeCore::selection_extend_key_impl,
        caret_browse_key: RuntimeCore::caret_browse_key_impl,
        set_caret_browse_selection: RuntimeCore::set_caret_browse_selection_impl,
        press_selection_for: RuntimeCore::press_selection_for_impl,
        selection_drag: RuntimeCore::selection_drag_impl,
        step_text_drag_move: RuntimeCore::step_text_drag_move_impl,
        handoff_text_drag_to_drag_out: RuntimeCore::handoff_text_drag_to_drag_out_impl,
        finish_text_drag_on_release: RuntimeCore::finish_text_drag_on_release_impl,
        edge_scroll_moved: RuntimeCore::edge_scroll_moved_impl,
        fire_edge_scroll: RuntimeCore::fire_edge_scroll_impl,
        paint_selectable_text: paint_selectable_text_dispatch,
        apply_frozen_in_flatten: selectable::freeze::apply_frozen_in_flatten,
        apply_frozen_offscreen: selectable::freeze::apply_frozen_offscreen,
        apply_select_request: RuntimeCore::apply_select_request_impl,
        selection_changes: RuntimeCore::selection_changes_impl,
        drive_pending_caret: RuntimeCore::drive_pending_caret_impl,
        prune_text_selection: RuntimeCore::prune_text_selection_impl,
        clear_text_selection: RuntimeCore::clear_text_selection_impl,
        selection_ranges: RuntimeCore::selection_ranges_impl,
        #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
        note_primary_selection: RuntimeCore::note_primary_selection_impl,
        #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
        serve_primary: RuntimeCore::serve_primary_impl,
        #[cfg(any(target_os = "ios", target_os = "windows", any(test, feature = "test-helpers")))]
        can_perform_selection_edit_action: can_perform_selection_edit_action_impl,
        #[cfg(any(target_os = "ios", target_os = "windows", any(test, feature = "test-helpers")))]
        perform_selection_edit_action: perform_selection_edit_action_impl,
    });
}

/// Returns `true` if the selection subsystem hook has already been registered in this process.
#[inline(always)]
#[doc(hidden)] pub fn selection_registered() -> bool {
    #[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
    {
        SELECTION_HOOK.get().is_some() || crate::el::used::selection_used()
    }
    #[cfg(not(any(feature = "text-selection", any(test, feature = "test-helpers"))))]
    {
        false
    }
}

/// Returns the registered selection subsystem hooks, or `None` if no selectable text, input, link,
/// or image-menu API has been used in this process.
#[inline(always)]
#[doc(hidden)] pub fn selection() -> Option<&'static SelectionHooks> {
    #[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
    {
        if let Some(h) = SELECTION_HOOK.get() {
            return Some(h);
        }
        if crate::el::used::selection_used() {
            register_selection_cold();
            return SELECTION_HOOK.get();
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn apply_frozen_in_flatten(
    frozen_map: &selectable::freeze::FrozenMap,
    path: &str,
    freeze_enabled: bool,
    in_secure: bool,
    selection_off: bool,
    inert: bool,
    has_input: bool,
    committing: bool,
    scale: f32,
    text: &mut Option<crate::cold::SharedBox<crate::el::TextSpec>>,
) -> Option<(Option<Box<types::LivePlaceholder>>, Option<u128>)> {
    if frozen_map.is_empty() {
        return None;
    }
    let Some(h) = selection() else {
        #[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
        debug_assert!(
            false,
            "apply_frozen_in_flatten dispatched with non-empty frozen map without selection hook registered"
        );
        return None;
    };
    (h.apply_frozen_in_flatten)(
        frozen_map,
        path,
        freeze_enabled,
        in_secure,
        selection_off,
        inert,
        has_input,
        committing,
        scale,
        text,
    )
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn apply_frozen_offscreen(
    row_el: &crate::El,
    list_path: &str,
    row_key: &str,
    parent_freeze: bool,
    parent_secure: bool,
    frozen: &selectable::freeze::FrozenMap,
    texts: &mut [selectable::virtual_selection::OffscreenText],
) {
    if frozen.is_empty() || texts.is_empty() {
        return;
    }
    let Some(h) = selection() else {
        #[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
        debug_assert!(
            false,
            "apply_frozen_offscreen dispatched with non-empty frozen map without selection hook registered"
        );
        return;
    };
    (h.apply_frozen_offscreen)(
        row_el,
        list_path,
        row_key,
        parent_freeze,
        parent_secure,
        frozen,
        texts,
    );
}

impl RuntimeCore {
    #[inline]
    #[doc(hidden)] pub fn open_image_menu_at(
        &mut self,
        app: &dyn ViewDriver,
        path: &str,
        x: f32,
        y: f32,
    ) -> bool {
        let Some(h) = selection() else {
            return false;
        };
        (h.open_image_menu_at)(self, app, path, x, y)
    }

    #[inline]
    #[doc(hidden)] pub fn selection_menu(
        &mut self,
        app: &dyn ViewDriver,
        path: &str,
        x: f32,
        y: f32,
        from_touch: bool,
    ) -> bool {
        let Some(h) = selection() else {
            return false;
        };
        (h.selection_menu)(self, app, path, x, y, from_touch)
    }

    #[inline]
    #[doc(hidden)] pub fn open_caret_browsing_selection_menu(
        &mut self,
        app: &dyn ViewDriver,
        target: usize,
        fallback: (f32, f32),
    ) -> bool {
        let Some(h) = selection() else {
            return false;
        };
        (h.open_caret_browsing_selection_menu)(self, app, target, fallback)
    }

    #[inline]
    #[doc(hidden)] pub fn open_link_menu(
        &mut self,
        app: &dyn ViewDriver,
        path: &str,
        k: usize,
        x: f32,
        y: f32,
        at: Option<(f32, f32)>,
    ) -> bool {
        let Some(h) = selection() else {
            return false;
        };
        (h.open_link_menu)(self, app, path, k, x, y, at)
    }

    #[inline]
    #[doc(hidden)] pub fn selection_key(
        &mut self,
        app: &dyn ViewDriver,
        ev: &KeyEvent,
        tx: &mut Tx,
    ) -> bool {
        let Some(h) = selection() else {
            return false;
        };
        (h.selection_key)(self, app, ev, tx)
    }

    #[inline]
    #[doc(hidden)] pub fn selection_extend_key(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        one: &mut Tx,
    ) -> bool {
        let Some(h) = selection() else {
            return false;
        };
        (h.selection_extend_key)(self, app, ev, one)
    }

    #[inline]
    #[doc(hidden)] pub fn caret_browse_key(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        one: &mut Tx,
    ) -> bool {
        let Some(h) = selection() else {
            return false;
        };
        (h.caret_browse_key)(self, app, ev, one)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    #[doc(hidden)] pub fn set_caret_browse_selection(
        &mut self,
        app: &mut dyn AppDriver,
        host_path: &str,
        anchor_path: String,
        anchor: usize,
        focus_path: String,
        focus: usize,
    ) -> bool {
        let Some(h) = selection() else {
            return false;
        };
        (h.set_caret_browse_selection)(
            self,
            app,
            host_path,
            anchor_path,
            anchor,
            focus_path,
            focus,
        )
    }

    #[inline]
    #[doc(hidden)] pub fn press_selection_for(
        &mut self,
        target: Option<usize>,
        x: f32,
        y: f32,
        touch: bool,
    ) {
        if let Some(h) = selection() {
            (h.press_selection_for)(self, target, x, y, touch);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn selection_drag(&mut self, x: f32, y: f32) {
        if let Some(h) = selection() {
            (h.selection_drag)(self, x, y);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn step_text_drag_move(
        &mut self,
        app: &dyn ViewDriver,
        x: f32,
        y: f32,
        allow_start_and_handoff: bool,
    ) {
        if let Some(h) = selection() {
            (h.step_text_drag_move)(self, app, x, y, allow_start_and_handoff);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn handoff_text_drag_to_drag_out(&mut self, at: (f32, f32)) -> bool {
        let Some(h) = selection() else {
            return false;
        };
        (h.handoff_text_drag_to_drag_out)(self, at)
    }

    #[inline]
    #[doc(hidden)] pub fn finish_text_drag_on_release(&mut self, x: f32, y: f32) -> bool {
        let Some(h) = selection() else {
            return false;
        };
        (h.finish_text_drag_on_release)(self, x, y)
    }

    #[inline]
    #[doc(hidden)] pub fn edge_scroll_moved(&mut self, x: f32, y: f32) {
        if let Some(h) = selection() {
            (h.edge_scroll_moved)(self, x, y);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn fire_edge_scroll(&mut self) {
        if let Some(h) = selection() {
            (h.fire_edge_scroll)(self);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn paint_selectable_text(
        &mut self,
        leaf: &mut paint::state::TextLeaf,
        sel_ranges: &[(usize, usize, usize)],
        mark_ranges: &[(usize, usize, usize)],
    ) {
        if let Some(h) = selection() {
            (h.paint_selectable_text)(self, leaf, sel_ranges, mark_ranges);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn paint_selectable_text_sorted(
        &mut self,
        leaf: &mut paint::state::TextLeaf,
        sel_ranges: selectable::SortedSelectionRanges<'_>,
        mark_ranges: &[(usize, usize, usize)],
    ) {
        if let Some(h) = selection() {
            #[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
            if std::ptr::fn_addr_eq(
                h.paint_selectable_text,
                paint_selectable_text_dispatch as RawSelectablePaintFn,
            ) {
                // Load `selection_paint()` before reading the paired slot so its bootstrap
                // publishes `SELECTION_PAINT_SORTED_HOOK` first (Acquire/Release ordering).
                let active = super::paint::selection_paint().paint_selectable_text;
                if let Some(sorted) =
                    resolve_sorted_selectable_paint(active, SELECTION_PAINT_SORTED_HOOK.get().copied())
                {
                    sorted(self, leaf, sel_ranges, mark_ranges);
                    return;
                }
                active(self, leaf, sel_ranges.as_slice(), mark_ranges);
                return;
            }
            (h.paint_selectable_text)(self, leaf, sel_ranges.as_slice(), mark_ranges);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn apply_select_request(
        &mut self,
        app: &dyn ViewDriver,
        request: SelectRequest,
        from_change: bool,
    ) {
        let Some(h) = selection() else {
            #[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
            debug_assert!(
                false,
                "apply_select_request dispatched without selection hook registered"
            );
            return;
        };
        (h.apply_select_request)(self, app, request, from_change);
    }

    #[inline]
    #[doc(hidden)] pub fn selection_changes(&mut self, app: &dyn ViewDriver) -> Vec<Action> {
        let Some(h) = selection() else {
            return Vec::new();
        };
        (h.selection_changes)(self, app)
    }

    #[inline]
    #[doc(hidden)] pub fn drive_pending_caret(&mut self, app: &mut dyn AppDriver) {
        if let Some(h) = selection() {
            (h.drive_pending_caret)(self, app);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn prune_text_selection(&mut self) {
        if let Some(h) = selection() {
            (h.prune_text_selection)(self);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn clear_text_selection(&mut self) {
        if let Some(h) = selection() {
            (h.clear_text_selection)(self);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn selection_ranges(&self) -> Vec<(usize, usize, usize)> {
        let Some(h) = selection() else {
            return Vec::new();
        };
        (h.selection_ranges)(self)
    }

    #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn note_primary_selection(&mut self, app: &mut dyn AppDriver) {
        #[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
        if let Some(h) = selection() {
            (h.note_primary_selection)(self, app);
        }
        #[cfg(not(any(feature = "text-selection", any(test, feature = "test-helpers"))))]
        self.note_primary_selection_impl(app);
    }

    #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn serve_primary(&mut self, app: &mut dyn AppDriver) {
        #[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
        if let Some(h) = selection() {
            (h.serve_primary)(self, app);
        }
        #[cfg(not(any(feature = "text-selection", any(test, feature = "test-helpers"))))]
        self.serve_primary_impl(app);
    }

    #[cfg(any(target_os = "ios", target_os = "windows", any(test, feature = "test-helpers")))]
    #[cfg_attr(not(any(target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn can_perform_selection_edit_action(
        &self,
        action: crate::runtime::field_menu::EditAction,
    ) -> bool {
        let Some(h) = selection() else {
            return false;
        };
        (h.can_perform_selection_edit_action)(self, action)
    }

    #[cfg(any(target_os = "ios", target_os = "windows", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn perform_selection_edit_action(
        &mut self,
        app: &mut dyn AppDriver,
        action: crate::runtime::field_menu::EditAction,
    ) -> bool {
        let Some(h) = selection() else {
            return false;
        };
        (h.perform_selection_edit_action)(self, app, action)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cx, El, Env, Runtime, el};

    #[test]
    fn primary_selection_hooks_are_noop_without_active_request() {
        register_selection();
        assert!(selection().is_some());

        fn view(_: &(), _: &mut Cx<()>) -> El {
            el()
        }

        let mut rt = Runtime::new((), view, (100.0, 100.0), Env::new(false, 1.0));
        let (core, mut app) = rt.split_mut();
        core.note_primary_selection(&mut app);
        core.serve_primary(&mut app);

        assert!(!core.edit.primary.claim);
        assert!(!core.edit.primary.wanted);
        assert!(core.edit.primary.served.is_none());
    }
}
