//! Bounded, 100%-safe thread-local cache for stateless (zero-sized, non-drop) handler closures.
//!
//! Repeatedly constructing elements with non-capturing closures such as
//! `.on_press(|_: &mut S| ...)`, `.on_hover(...)`, `.on_key(...)`, `.on_edit(|s: &mut S| &mut s.draft)`,
//! `.on_submit(...)`, modal/scroll/canvas setters, or erased handle constructors otherwise
//! allocates a fresh `Rc<dyn Fn(...)>` control block every build even though the closure carries
//! zero runtime state. Caching those `Rc`s by `(Marker, S, F)` eliminates the repeated heap
//! allocation and makes `Rc::ptr_eq` hold across identical builds while keeping every distinct
//! wrapper shape (for example [`TxHandler::new`](super::TxHandler::new) vs
//! [`TxHandler::try_new`](super::TxHandler::try_new), or
//! [`EditLens::new`](super::EditLens::new) vs [`EditLens::new_opt`](super::EditLens::new_opt))
//! disjoint.
//!
//! Each cache keeps a 4-slot inline MRU probed by [`TypeId`] equality (zero hashing and zero map
//! allocation when a thread uses four or fewer distinct handlers) backed by an [`FxHashMap`]
//! capped at [`MAX_CACHE_LEN`] total entries. All TLS accesses use `try_with` and
//! `try_borrow_mut` with a direct-allocation fallback so TLS teardown or re-entrancy can never
//! panic. A single per-thread [`rune_core::rest_hooks::register_thread_rest_hook`] callback
//! drains all caches (and frees their overflow map capacity) back to `0 B` on idle `rest()`.

use std::any::TypeId;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune_core::fx::{FxBuildHasher, FxHashMap};
use rune_core::tls::LocalKey;

use crate::edit::TextEdit;
use crate::el::{
    A11yActionFn, AnimCompleteFn, AnyPressFn, AtBottomFn, BackGestureFn, DragEndFn, DragFn,
    DragOutFn, EditFn, FieldMenuBuildFn, FieldMenuPickFn, HoverOffsetHandlerFn, InputCopyFn,
    InputKeyFn, InputPasteFn, InputPressFn, LanguagesFn, LayoutTxFn, LinkHandlerFn,
    LinkHoverHandlerFn, LinkSecondaryHandlerFn, MagicTapFn, PillPressFn, PointerEvent, PointerFn,
    PointerMotionFn, PointerPress, PressFn, ScrollSnapFn, SelectionChangeFn, SelectionMenuBuildFn,
    SelectionMenuPickFn, SetValueFn, StepFn, SystemContextMenuBuildFn, Tx, VisibleRowsDetailFn,
    VisibleRowsFn, WindowFocusFn,
};
use crate::input::canvas_input::{
    ButtonFn, GestureArenaFn, GestureArenaSetupFn, MagnifyFn, RotateFn, SmartMagnifyFn, TouchFn,
    WheelFn,
};
use crate::input::physical_input::Handler as PhysicalInputFn;
use crate::states::{downcast, edit_fn};

/// Inline MRU slots checked by [`TypeId`] equality before consulting the overflow map.
pub(crate) const MRU_LEN: usize = 4;

/// Maximum distinct `(Marker, S, F)` entries retained per thread-local cache (including inline
/// MRU slots). When full, uncached keys fall back to fresh allocation without growing unbounded.
pub(crate) const MAX_CACHE_LEN: usize = 256;

/// Wrapper marker for [`IntoPressHandler`](super::IntoPressHandler) (`Fn(&mut S)`).
pub(crate) struct PressStateOnly;

/// Wrapper marker for [`TxHandler::new`](super::TxHandler::new) (`downcast::<S>`).
pub(crate) struct PressTx;

/// Wrapper marker for [`TxHandler::try_new`](super::TxHandler::try_new) (`cast::<S>`).
pub(crate) struct PressTryTx;

/// Wrapper marker for [`El::on_drawn_layout_tx`](crate::El::on_drawn_layout_tx).
pub(crate) struct LayoutTx;

/// Constructor marker for erased handle `new` constructors (paired with the concrete handle type).
pub(crate) struct HandleNew;

/// Constructor marker for erased handle `any` constructors (paired with the concrete handle type).
pub(crate) struct HandleAny;

/// Constructor marker for erased handle `try_new` constructors (paired with the handle type).
pub(crate) struct HandleTryNew;

/// Constructor marker for erased handle `from_erased` constructors (paired with the handle type).
pub(crate) struct HandleFromErased;

/// Wrapper marker for [`El::on_action_id`](crate::El::on_action_id).
pub(crate) struct OnActionId;

/// Wrapper marker for [`El::on_action_any`](crate::El::on_action_any).
pub(crate) struct OnActionAny;

/// Wrapper marker for [`EditLens::new`](super::EditLens::new).
pub(crate) struct EditNew;

/// Wrapper marker for [`EditLens::new_opt`](super::EditLens::new_opt).
pub(crate) struct EditNewOpt;

/// Wrapper marker for [`EditLens::from_erased`](super::EditLens::from_erased).
pub(crate) struct EditFromErased;

/// Wrapper marker for [`EditLens::from_erased_opt`](super::EditLens::from_erased_opt).
pub(crate) struct EditFromErasedOpt;

/// Wrapper marker for [`SecretEditLens::new`](super::SecretEditLens::new).
pub(crate) struct SecretEditNew;

/// Wrapper marker for [`SecretEditLens::new_opt`](super::SecretEditLens::new_opt).
pub(crate) struct SecretEditNewOpt;

/// Wrapper marker for [`SecretEditLens::from_erased`](super::SecretEditLens::from_erased).
pub(crate) struct SecretEditFromErased;

/// Wrapper marker for [`SecretEditLens::from_erased_opt`](super::SecretEditLens::from_erased_opt).
pub(crate) struct SecretEditFromErasedOpt;

struct OnEdit;
struct OnEditOpt;
struct OnSubmit;
struct OnMount;
struct OnUnmount;
struct OnLayout;
struct OnLayoutTx;
struct ChainOnLayoutTx;
struct OnLayoutAny;
struct OnLayoutAnyExact;
struct ScreenLayout;
struct OnDrawnLayout;
struct ChainOnDrawnLayoutTx;
struct OnVisible;
struct OnVisibleAny;
struct OnPointerMove;
struct OnPointerMoveLocal;
struct OnPointerMoveAny;
struct OnHover;
struct OnHoverChange;
struct OnHoverChangeAny;
struct OnPressingChange;
struct OnPressingChangeAny;
struct ModalDismiss;
struct ModalDismissTx;
struct OnEscape;
struct ChainOnEscape;
struct KeyLayer;
struct KeyLayerUp;
struct OnAtBottom;
struct OnGrowthSettled;
struct OnFarFromBottom;
struct OnScrollTailGap;
struct OnNearTop;
struct OnSmartMagnify;
struct OnGestureArena;
struct OnGestureArenaAny;
struct OnKeyUp;
struct CanvasGestureSetup;
struct HandlerGestureSetup;

/// Two-tier MRU + bounded overflow map whose key sets stay strictly disjoint.
struct ZstCache {
    mru: [Option<(TypeId, CachedValue)>; MRU_LEN],
    overflow: FxHashMap<TypeId, CachedValue>,
}

impl ZstCache {
    const fn new() -> Self {
        Self {
            mru: [const { None }; MRU_LEN],
            overflow: FxHashMap::with_hasher(FxBuildHasher),
        }
    }

    #[inline]
    fn get(&mut self, key: TypeId) -> Option<CachedValue> {
        for i in 0..MRU_LEN {
            if let Some((k, val)) = &self.mru[i]
                && *k == key
            {
                let hit = val.clone();
                if i != 0 {
                    self.mru[..=i].rotate_right(1);
                }
                return Some(hit);
            }
        }
        if self.overflow.is_empty() {
            return None;
        }
        self.get_overflow(key)
    }

    #[cold]
    #[inline(never)]
    fn get_overflow(&mut self, key: TypeId) -> Option<CachedValue> {
        let val = self.overflow.remove(&key)?;
        let hit = val.clone();
        self.mru.rotate_right(1);
        if let Some((ev_k, ev_val)) = self.mru[0].replace((key, val)) {
            self.overflow.insert(ev_k, ev_val);
        }
        Some(hit)
    }

    /// Inserts `(key, val)` if absent and under [`MAX_CACHE_LEN`]; returns `Some(val)` when
    /// skipped so the caller can drop it outside the `RefCell` borrow.
    fn insert(&mut self, key: TypeId, val: CachedValue) -> Option<CachedValue> {
        if self
            .mru
            .iter()
            .any(|slot| matches!(slot, Some((k, _)) if *k == key))
            || self.overflow.contains_key(&key)
        {
            return Some(val);
        }
        if let Some(empty) = self.mru.iter().position(Option::is_none) {
            self.mru[empty] = Some((key, val));
            self.mru[..=empty].rotate_right(1);
            return None;
        }
        if self.overflow.len() >= MAX_CACHE_LEN - MRU_LEN {
            return Some(val);
        }
        self.mru.rotate_right(1);
        if let Some((ev_k, ev_val)) = self.mru[0].replace((key, val)) {
            self.overflow.insert(ev_k, ev_val);
        }
        None
    }

    fn clear(&mut self) -> ([Option<(TypeId, CachedValue)>; MRU_LEN], FxHashMap<TypeId, CachedValue>) {
        (
            std::mem::replace(&mut self.mru, [const { None }; MRU_LEN]),
            std::mem::take(&mut self.overflow),
        )
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.mru.iter().flatten().count() + self.overflow.len()
    }
}

/// Binds each handler `Rc` type to its slot and `CachedValue` arm so `ZstCache` and its
/// `FxHashMap` compile once instead of once per handler signature.
trait CacheSlotValue: Clone + 'static {
    fn slot() -> &'static LocalKey<RefCell<ZstCache>>;
    fn into_cached(self) -> CachedValue;
    fn from_cached(value: CachedValue) -> Option<Self>;
}

/// Maps a cached erased handler `Rc` type to its bounded thread-local cache.
pub(crate) trait CachedHandler: Clone + 'static {
    fn get_or_init<Tag: 'static, S: 'static, F: 'static>(
        f: F,
        init: impl FnOnce(F) -> Self,
    ) -> Self;

    #[cfg(test)]
    fn cache_stats() -> (usize, usize);
}

macro_rules! define_cached_handlers {
    ($($Slot:ident : $Ty:ident),* $(,)?) => {
        #[derive(Clone)]
        enum CachedValue { $($Ty($Ty),)* }

        rune_core::tls::thread_local! {
            $(static $Slot: RefCell<ZstCache> = const { RefCell::new(ZstCache::new()) };)*
            static REST_HOOK_REGISTERED: Cell<bool> = const { Cell::new(false) };
        }

        /// Drains all thread-local ZST handler caches and frees overflow map capacity back to `0 B`.
        pub(crate) fn clear_caches() {
            $(clear_slot(&$Slot);)*
        }

        #[cfg(test)]
        pub(super) fn all_slot_stats() -> Vec<(usize, usize)> {
            vec![$(slot_stats(&$Slot)),*]
        }

        $(
            impl CacheSlotValue for $Ty {
                #[inline]
                fn slot() -> &'static LocalKey<RefCell<ZstCache>> { &$Slot }
                #[inline]
                fn into_cached(self) -> CachedValue { CachedValue::$Ty(self) }
                #[inline]
                fn from_cached(value: CachedValue) -> Option<Self> {
                    match value { CachedValue::$Ty(v) => Some(v), _ => None }
                }
            }

            impl CachedHandler for $Ty {
                #[inline]
                fn get_or_init<Tag: 'static, S: 'static, F: 'static>(
                    f: F,
                    init: impl FnOnce(F) -> Self,
                ) -> Self {
                    cached_in::<Tag, S, F, Self>(f, init)
                }

                #[cfg(test)]
                fn cache_stats() -> (usize, usize) {
                    slot_stats(&$Slot)
                }
            }
        )*
    };
}

// Each entry must be a distinct underlying Rust `Rc<dyn Fn(...)>` type (identical aliases such as
// `ActionFn` = `MagicTapFn`, `StepLimitFn` = `WindowFocusFn`, `LinkFocusHandlerFn` =
// `LinkHoverHandlerFn`, and `SystemContextMenuActionFn` = `LinkHandlerFn` share one slot).
define_cached_handlers! {
    PRESS_CACHE: PressFn,
    LAYOUT_TX_CACHE: LayoutTxFn,
    EDIT_CACHE: EditFn,
    INPUT_KEY_CACHE: InputKeyFn,
    WINDOW_FOCUS_CACHE: WindowFocusFn,
    DRAG_CACHE: DragFn,
    POINTER_CACHE: PointerFn,
    WHEEL_CACHE: WheelFn,
    STEP_CACHE: StepFn,
    SET_VALUE_CACHE: SetValueFn,
    MAGNIFY_CACHE: MagnifyFn,
    A11Y_ACTION_CACHE: A11yActionFn,
    MAGIC_TAP_CACHE: MagicTapFn,
    BACK_GESTURE_CACHE: BackGestureFn,
    POINTER_MOTION_CACHE: PointerMotionFn,
    PHYSICAL_INPUT_CACHE: PhysicalInputFn,
    VISIBLE_ROWS_CACHE: VisibleRowsFn,
    VISIBLE_ROWS_DETAIL_CACHE: VisibleRowsDetailFn,
    AT_BOTTOM_CACHE: AtBottomFn,
    SCROLL_SNAP_CACHE: ScrollSnapFn,
    SELECTION_CHANGE_CACHE: SelectionChangeFn,
    ROTATE_CACHE: RotateFn,
    SMART_MAGNIFY_CACHE: SmartMagnifyFn,
    BUTTON_CACHE: ButtonFn,
    DRAG_END_CACHE: DragEndFn,
    ANY_PRESS_CACHE: AnyPressFn,
    LANGUAGES_CACHE: LanguagesFn,
    TOUCH_CACHE: TouchFn,
    GESTURE_ARENA_CACHE: GestureArenaFn,
    GESTURE_ARENA_SETUP_CACHE: GestureArenaSetupFn,
    INPUT_PASTE_CACHE: InputPasteFn,
    INPUT_COPY_CACHE: InputCopyFn,
    INPUT_PRESS_CACHE: InputPressFn,
    LINK_CACHE: LinkHandlerFn,
    LINK_SECONDARY_CACHE: LinkSecondaryHandlerFn,
    LINK_HOVER_CACHE: LinkHoverHandlerFn,
    HOVER_OFFSET_CACHE: HoverOffsetHandlerFn,
    PILL_PRESS_CACHE: PillPressFn,
    FIELD_MENU_BUILD_CACHE: FieldMenuBuildFn,
    FIELD_MENU_PICK_CACHE: FieldMenuPickFn,
    DRAG_OUT_CACHE: DragOutFn,
    ANIM_COMPLETE_CACHE: AnimCompleteFn,
    SELECTION_MENU_BUILD_CACHE: SelectionMenuBuildFn,
    SELECTION_MENU_PICK_CACHE: SelectionMenuPickFn,
    SYSTEM_CONTEXT_MENU_BUILD_CACHE: SystemContextMenuBuildFn,
}

const _: () = assert!(std::mem::size_of::<CachedValue>() <= std::mem::size_of::<PressFn>() + std::mem::align_of::<PressFn>());

#[inline(never)]
fn get_cached(slot: &'static LocalKey<RefCell<ZstCache>>, key: TypeId) -> Option<CachedValue> {
    slot.try_with(|cell| cell.try_borrow_mut().ok()?.get(key))
        .ok()
        .flatten()
}

#[inline(never)]
fn get_typed<V: CacheSlotValue>(key: TypeId) -> Option<V> {
    get_cached(V::slot(), key).and_then(V::from_cached)
}

#[cold]
#[inline(never)]
fn insert_cold(slot: &'static LocalKey<RefCell<ZstCache>>, key: TypeId, val: CachedValue) {
    let mut need_hook = false;
    let mut val = Some(val);
    slot.try_with(|cell| {
        if let Ok(mut cache) = cell.try_borrow_mut()
            && let Some(item) = val.take()
        {
            val = cache.insert(key, item);
            if val.is_none() {
                need_hook = true;
            }
        }
    })
    .ok();
    drop(val);
    if need_hook {
        register_rest_hook_once();
    }
}

#[cold]
#[inline(never)]
fn insert_typed<V: CacheSlotValue>(key: TypeId, val: &V) {
    insert_cold(V::slot(), key, val.clone().into_cached());
}

#[cold]
#[inline(never)]
fn register_rest_hook_once() {
    let should_register = REST_HOOK_REGISTERED
        .try_with(|flag| !flag.replace(true))
        .unwrap_or(false);
    if should_register {
        rune_core::rest_hooks::register_thread_rest_hook(clear_caches);
    }
}

#[cold]
#[inline(never)]
fn clear_slot(slot: &'static LocalKey<RefCell<ZstCache>>) {
    let drained = slot
        .try_with(|cell| cell.try_borrow_mut().ok().map(|mut cache| cache.clear()))
        .ok()
        .flatten();
    drop(drained);
}

#[cold]
#[inline(never)]
fn miss_zst<F, V: CacheSlotValue>(key: TypeId, f: F, init: impl FnOnce(F) -> V) -> V {
    let val = init(f);
    insert_typed(key, &val);
    val
}

#[inline]
fn cached_in<Tag: 'static, S: 'static, F: 'static, V: CacheSlotValue>(
    f: F,
    init: impl FnOnce(F) -> V,
) -> V {
    if const { std::mem::size_of::<F>() == 0 && !std::mem::needs_drop::<F>() } {
        let key = TypeId::of::<(Tag, S, F)>();
        if let Some(hit) = get_typed::<V>(key) {
            return hit;
        }
        miss_zst(key, f, init)
    } else {
        init(f)
    }
}

/// Returns a cached [`PressFn`] when `F` is a zero-sized, non-drop type keyed by `(Tag, S, F)`,
/// or constructs a fresh one via `init`.
#[inline]
pub(crate) fn cached_press<Tag: 'static, S: 'static, F: 'static>(
    f: F,
    init: impl FnOnce(F) -> PressFn,
) -> PressFn {
    cached_in::<Tag, S, F, PressFn>(f, init)
}

/// Returns a cached [`EditFn`] when `F` is a zero-sized, non-drop type keyed by `(Tag, S, F)`,
/// or constructs a fresh one via `init`.
#[inline]
pub(crate) fn cached_edit<Tag: 'static, S: 'static, F: 'static>(
    f: F,
    init: impl FnOnce(F) -> EditFn,
) -> EditFn {
    cached_in::<Tag, S, F, EditFn>(f, init)
}

/// Returns a cached [`LayoutTxFn`] when `F` is a zero-sized, non-drop type keyed by
/// `(Tag, S, F)`, or constructs a fresh one via `init`.
#[inline]
pub(crate) fn cached_layout_tx<Tag: 'static, S: 'static, F: 'static>(
    f: F,
    init: impl FnOnce(F) -> LayoutTxFn,
) -> LayoutTxFn {
    cached_in::<Tag, S, F, LayoutTxFn>(f, init)
}

#[inline]
fn cached_press_tx<Tag: 'static, S: 'static, F: Fn(&mut S, &mut Tx) + 'static>(f: F) -> PressFn {
    cached_press::<Tag, S, F>(f, |f| -> PressFn { Rc::new(move |s, tx| f(downcast::<S>(s), tx)) })
}

#[inline]
fn cached_layout_state<Tag: 'static, S: 'static, F: Fn(&mut S, [f32; 4]) + 'static>(
    f: F,
) -> LayoutTxFn {
    cached_layout_tx::<Tag, S, F>(f, |f| -> LayoutTxFn {
        Rc::new(move |s, r, _| f(downcast::<S>(s), r))
    })
}

#[inline]
fn cached_layout_state_tx<Tag: 'static, S: 'static, F: Fn(&mut S, [f32; 4], &mut Tx) + 'static>(
    f: F,
) -> LayoutTxFn {
    cached_layout_tx::<Tag, S, F>(f, |f| -> LayoutTxFn {
        Rc::new(move |s, r, tx| f(downcast::<S>(s), r, tx))
    })
}

#[inline]
fn cached_layout_any<Tag: 'static, F: Fn([f32; 4], &mut Tx) + 'static>(f: F) -> LayoutTxFn {
    cached_layout_tx::<Tag, (), F>(f, |f| -> LayoutTxFn { Rc::new(move |_, r, tx| f(r, tx)) })
}

/// Builds (and caches when stateless) the [`EditFn`] for [`El::on_edit`](crate::El::on_edit).
#[inline]
pub(crate) fn cached_on_edit<
    S: 'static,
    F: for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static,
>(
    f: F,
) -> EditFn {
    cached_edit::<OnEdit, S, F>(f, |f| -> EditFn {
        Rc::new(edit_fn(move |s| Some(f(downcast::<S>(s)))))
    })
}

/// Builds (and caches when stateless) the [`EditFn`] for
/// [`El::on_edit_opt`](crate::El::on_edit_opt).
#[inline]
pub(crate) fn cached_on_edit_opt<
    S: 'static,
    F: for<'a> Fn(&'a mut S) -> Option<&'a mut TextEdit> + 'static,
>(
    f: F,
) -> EditFn {
    cached_edit::<OnEditOpt, S, F>(f, |f| -> EditFn {
        Rc::new(edit_fn(move |s| f(downcast::<S>(s))))
    })
}

/// Builds (and caches when stateless) the [`PressFn`] for [`El::on_submit`](crate::El::on_submit).
#[inline]
pub(crate) fn cached_on_submit<S: 'static, F: Fn(&mut S, &mut Tx) + 'static>(f: F) -> PressFn {
    cached_press_tx::<OnSubmit, S, F>(f)
}

/// Builds (and caches when stateless) the [`PressFn`] for [`El::on_mount`](crate::El::on_mount).
#[inline]
pub(crate) fn cached_on_mount<S: 'static, F: Fn(&mut S, &mut Tx) + 'static>(f: F) -> PressFn {
    cached_press_tx::<OnMount, S, F>(f)
}

/// Builds (and caches when stateless) the [`PressFn`] for
/// [`El::on_unmount`](crate::El::on_unmount).
#[inline]
pub(crate) fn cached_on_unmount<S: 'static, F: Fn(&mut S, &mut Tx) + 'static>(f: F) -> PressFn {
    cached_press_tx::<OnUnmount, S, F>(f)
}

/// Builds (and caches when stateless) the [`LayoutTxFn`] for
/// [`El::on_layout`](crate::El::on_layout).
#[inline]
pub(crate) fn cached_on_layout<S: 'static, F: Fn(&mut S, [f32; 4]) + 'static>(
    f: F,
) -> LayoutTxFn {
    cached_layout_state::<OnLayout, S, F>(f)
}

/// Builds (and caches when stateless) the [`LayoutTxFn`] for
/// [`El::on_layout_tx`](crate::El::on_layout_tx).
#[inline]
pub(crate) fn cached_on_layout_tx<S: 'static, F: Fn(&mut S, [f32; 4], &mut Tx) + 'static>(
    f: F,
) -> LayoutTxFn {
    cached_layout_state_tx::<OnLayoutTx, S, F>(f)
}

/// Builds (and caches when stateless) the [`LayoutTxFn`] for
/// [`El::chain_on_layout_tx`](crate::El::chain_on_layout_tx).
#[inline]
pub(crate) fn cached_chain_layout_tx<S: 'static, F: Fn(&mut S, [f32; 4], &mut Tx) + 'static>(
    f: F,
) -> LayoutTxFn {
    cached_layout_state_tx::<ChainOnLayoutTx, S, F>(f)
}

/// Builds (and caches when stateless) the [`LayoutTxFn`] for
/// [`El::on_layout_any`](crate::El::on_layout_any).
#[inline]
pub(crate) fn cached_on_layout_any<F: Fn([f32; 4], &mut Tx) + 'static>(f: F) -> LayoutTxFn {
    cached_layout_any::<OnLayoutAny, F>(f)
}

/// Builds (and caches when stateless) the [`LayoutTxFn`] for
/// [`El::on_layout_any_exact`](crate::El::on_layout_any_exact).
#[inline]
pub(crate) fn cached_on_layout_any_exact<F: Fn([f32; 4], &mut Tx) + 'static>(f: F) -> LayoutTxFn {
    cached_layout_any::<OnLayoutAnyExact, F>(f)
}

/// Builds (and caches when stateless) the [`LayoutTxFn`] for
/// [`El::on_screen_layout`](crate::El::on_screen_layout).
#[inline]
pub(crate) fn cached_on_screen_layout<S: 'static, F: Fn(&mut S, [f32; 4]) + 'static>(
    f: F,
) -> LayoutTxFn {
    cached_layout_state::<ScreenLayout, S, F>(f)
}

/// Builds (and caches when stateless) the [`LayoutTxFn`] for
/// [`El::on_drawn_layout`](crate::El::on_drawn_layout).
#[inline]
pub(crate) fn cached_on_drawn_layout<S: 'static, F: Fn(&mut S, [f32; 4]) + 'static>(
    f: F,
) -> LayoutTxFn {
    cached_layout_state::<OnDrawnLayout, S, F>(f)
}

/// Builds (and caches when stateless) the [`LayoutTxFn`] for
/// [`El::on_drawn_layout_tx`](crate::El::on_drawn_layout_tx).
#[inline]
pub(crate) fn cached_drawn_layout_tx<S: 'static, F: Fn(&mut S, [f32; 4], &mut Tx) + 'static>(
    f: F,
) -> LayoutTxFn {
    cached_layout_state_tx::<LayoutTx, S, F>(f)
}

/// Builds (and caches when stateless) the [`LayoutTxFn`] for
/// [`El::chain_on_drawn_layout_tx`](crate::El::chain_on_drawn_layout_tx).
#[inline]
pub(crate) fn cached_chain_drawn_layout_tx<
    S: 'static,
    F: Fn(&mut S, [f32; 4], &mut Tx) + 'static,
>(
    f: F,
) -> LayoutTxFn {
    cached_layout_state_tx::<ChainOnDrawnLayoutTx, S, F>(f)
}

#[inline]
fn cached_press_state<Tag: 'static, S: 'static, F: Fn(&mut S) + 'static>(f: F) -> PressFn {
    cached_press::<Tag, S, F>(f, |f| -> PressFn { Rc::new(move |s, _| f(downcast::<S>(s))) })
}

#[inline]
fn cached_bool_state<Tag: 'static, S: 'static, F: Fn(&mut S, bool, &mut Tx) + 'static>(
    f: F,
) -> WindowFocusFn {
    cached_in::<Tag, S, F, WindowFocusFn>(f, |f| -> WindowFocusFn {
        Rc::new(move |s, on, tx| f(downcast::<S>(s), on, tx))
    })
}

#[inline]
fn cached_bool_any<Tag: 'static, F: Fn(bool, &mut Tx) + 'static>(f: F) -> WindowFocusFn {
    cached_in::<Tag, (), F, WindowFocusFn>(f, |f| -> WindowFocusFn {
        Rc::new(move |_, on, tx| f(on, tx))
    })
}

#[inline]
fn cached_key_state<
    Tag: 'static,
    S: 'static,
    F: Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static,
>(
    f: F,
) -> InputKeyFn {
    cached_in::<Tag, S, F, InputKeyFn>(f, |f| -> InputKeyFn {
        Rc::new(move |s, key, tx| f(downcast::<S>(s), key, tx))
    })
}

#[inline]
fn cached_at_bottom_state<Tag: 'static, S: 'static, F: Fn(&mut S, bool) -> bool + 'static>(
    f: F,
) -> AtBottomFn {
    cached_in::<Tag, S, F, AtBottomFn>(f, |f| -> AtBottomFn {
        Rc::new(move |s, v| f(downcast::<S>(s), v))
    })
}

#[inline]
fn cached_gesture_setup<Tag: 'static, F: Fn(&mut crate::GestureArena) + 'static>(
    setup: F,
) -> GestureArenaSetupFn {
    cached_in::<Tag, (), F, GestureArenaSetupFn>(setup, |setup| -> GestureArenaSetupFn {
        Rc::new(move |arena, _, _| setup(arena))
    })
}

/// Builds (and caches when stateless) the [`WindowFocusFn`] for [`El::on_visible`](crate::El::on_visible).
#[inline]
pub(crate) fn cached_on_visible<S: 'static, F: Fn(&mut S, bool, &mut Tx) + 'static>(f: F) -> WindowFocusFn {
    cached_bool_state::<OnVisible, S, F>(f)
}

/// Builds (and caches when stateless) the [`WindowFocusFn`] for [`El::on_visible_any`](crate::El::on_visible_any).
#[inline]
pub(crate) fn cached_on_visible_any<F: Fn(bool, &mut Tx) + 'static>(f: F) -> WindowFocusFn {
    cached_bool_any::<OnVisibleAny, F>(f)
}

#[inline]
pub(crate) fn cached_on_pointer_move<S: 'static, F: Fn(&mut S, PointerPress) + 'static>(f: F) -> PointerFn {
    cached_in::<OnPointerMove, S, F, PointerFn>(f, |f| -> PointerFn {
        Rc::new(move |s, p, _| f(downcast::<S>(s), p.window()))
    })
}

#[inline]
pub(crate) fn cached_on_pointer_move_local<S: 'static, F: Fn(&mut S, PointerEvent, &mut Tx) + 'static>(f: F) -> PointerFn {
    cached_in::<OnPointerMoveLocal, S, F, PointerFn>(f, |f| -> PointerFn {
        Rc::new(move |s, p, tx| f(downcast::<S>(s), p, tx))
    })
}

#[inline]
pub(crate) fn cached_on_pointer_move_any<F: Fn(PointerEvent, &mut Tx) + 'static>(f: F) -> PointerFn {
    cached_in::<OnPointerMoveAny, (), F, PointerFn>(f, |f| -> PointerFn {
        Rc::new(move |_, p, tx| f(p, tx))
    })
}

#[inline]
pub(crate) fn cached_on_hover<S: 'static, F: Fn(&mut S) + 'static>(f: F) -> PressFn { cached_press_state::<OnHover, S, F>(f) }
#[inline]
pub(crate) fn cached_on_hover_change<S: 'static, F: Fn(&mut S, bool, &mut Tx) + 'static>(f: F) -> WindowFocusFn { cached_bool_state::<OnHoverChange, S, F>(f) }
#[inline]
pub(crate) fn cached_on_hover_change_any<F: Fn(bool, &mut Tx) + 'static>(f: F) -> WindowFocusFn { cached_bool_any::<OnHoverChangeAny, F>(f) }
#[inline]
pub(crate) fn cached_on_pressing_change<S: 'static, F: Fn(&mut S, bool, &mut Tx) + 'static>(f: F) -> WindowFocusFn { cached_bool_state::<OnPressingChange, S, F>(f) }
#[inline]
pub(crate) fn cached_on_pressing_change_any<F: Fn(bool, &mut Tx) + 'static>(f: F) -> WindowFocusFn { cached_bool_any::<OnPressingChangeAny, F>(f) }

#[inline]
pub(crate) fn cached_modal<S: 'static, F: Fn(&mut S) + 'static>(f: F) -> PressFn { cached_press_state::<ModalDismiss, S, F>(f) }
#[inline]
pub(crate) fn cached_modal_tx<S: 'static, F: Fn(&mut S, &mut Tx) + 'static>(f: F) -> PressFn { cached_press_tx::<ModalDismissTx, S, F>(f) }
#[inline]
pub(crate) fn cached_on_escape<S: 'static, F: Fn(&mut S, &mut Tx) + 'static>(f: F) -> PressFn { cached_press_tx::<OnEscape, S, F>(f) }
#[inline]
pub(crate) fn cached_chain_on_escape<S: 'static, F: Fn(&mut S, &mut Tx) + 'static>(f: F) -> PressFn { cached_press_tx::<ChainOnEscape, S, F>(f) }
#[inline]
pub(crate) fn cached_key_layer<S: 'static, F: Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static>(f: F) -> InputKeyFn { cached_key_state::<KeyLayer, S, F>(f) }
#[inline]
pub(crate) fn cached_key_layer_up<S: 'static, F: Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static>(f: F) -> InputKeyFn { cached_key_state::<KeyLayerUp, S, F>(f) }

#[inline]
pub(crate) fn cached_on_at_bottom<S: 'static, F: Fn(&mut S, bool) -> bool + 'static>(f: F) -> AtBottomFn { cached_at_bottom_state::<OnAtBottom, S, F>(f) }
#[inline]
pub(crate) fn cached_on_growth_settled<S: 'static, F: Fn(&mut S, &mut Tx) + 'static>(f: F) -> PressFn { cached_press_tx::<OnGrowthSettled, S, F>(f) }
#[inline]
pub(crate) fn cached_on_far_from_bottom<S: 'static, F: Fn(&mut S, bool) -> bool + 'static>(f: F) -> AtBottomFn { cached_at_bottom_state::<OnFarFromBottom, S, F>(f) }
#[inline]
pub(crate) fn cached_on_scroll_tail_gap<S: 'static, F: Fn(&mut S, bool) -> bool + 'static>(f: F) -> AtBottomFn { cached_at_bottom_state::<OnScrollTailGap, S, F>(f) }
#[inline]
pub(crate) fn cached_on_near_top<S: 'static, F: Fn(&mut S, bool) -> bool + 'static>(f: F) -> AtBottomFn { cached_at_bottom_state::<OnNearTop, S, F>(f) }

#[inline]
pub(crate) fn cached_canvas_state<Tag, S, E, F>(f: F) -> Rc<dyn Fn(crate::states::States<'_>, E, &mut Tx) -> bool>
where
    Tag: 'static,
    S: 'static,
    E: 'static,
    F: Fn(&mut S, E, &mut Tx) -> bool + 'static,
    Rc<dyn Fn(crate::states::States<'_>, E, &mut Tx) -> bool>: CachedHandler,
{
    <Rc<dyn Fn(crate::states::States<'_>, E, &mut Tx) -> bool> as CachedHandler>::get_or_init::<Tag, S, F>(
        f,
        |f| -> Rc<dyn Fn(crate::states::States<'_>, E, &mut Tx) -> bool> {
            Rc::new(move |s, e, tx| f(downcast::<S>(s), e, tx))
        },
    )
}

#[inline]
pub(crate) fn cached_canvas_any<Tag, E, F>(f: F) -> Rc<dyn Fn(crate::states::States<'_>, E, &mut Tx) -> bool>
where
    Tag: 'static,
    E: 'static,
    F: Fn(E, &mut Tx) -> bool + 'static,
    Rc<dyn Fn(crate::states::States<'_>, E, &mut Tx) -> bool>: CachedHandler,
{
    <Rc<dyn Fn(crate::states::States<'_>, E, &mut Tx) -> bool> as CachedHandler>::get_or_init::<Tag, (), F>(
        f,
        |f| -> Rc<dyn Fn(crate::states::States<'_>, E, &mut Tx) -> bool> {
            Rc::new(move |_, e, tx| f(e, tx))
        },
    )
}

#[inline]
pub(crate) fn cached_canvas_gesture_setup<F: Fn(&mut crate::GestureArena) + 'static>(setup: F) -> GestureArenaSetupFn { cached_gesture_setup::<CanvasGestureSetup, F>(setup) }
#[inline]
pub(crate) fn cached_handler_gesture_setup<F: Fn(&mut crate::GestureArena) + 'static>(setup: F) -> GestureArenaSetupFn { cached_gesture_setup::<HandlerGestureSetup, F>(setup) }
#[inline]
pub(crate) fn cached_on_smart_magnify<S: 'static, F: Fn(&mut S, f32, f32, &mut Tx) -> bool + 'static>(f: F) -> SmartMagnifyFn {
    cached_in::<OnSmartMagnify, S, F, SmartMagnifyFn>(f, |f| -> SmartMagnifyFn {
        Rc::new(move |s, x, y, tx| f(downcast::<S>(s), x, y, tx))
    })
}
#[inline]
pub(crate) fn cached_on_gesture_arena<S: 'static, F: Fn(&mut S, crate::ArenaOutput, &mut Tx) + 'static>(f: F) -> GestureArenaFn {
    cached_in::<OnGestureArena, S, F, GestureArenaFn>(f, |f| -> GestureArenaFn {
        Rc::new(move |s, out, tx| f(downcast::<S>(s), out, tx))
    })
}
#[inline]
pub(crate) fn cached_on_gesture_arena_any<F: Fn(crate::ArenaOutput, &mut Tx) + 'static>(f: F) -> GestureArenaFn {
    cached_in::<OnGestureArenaAny, (), F, GestureArenaFn>(f, |f| -> GestureArenaFn {
        Rc::new(move |_, out, tx| f(out, tx))
    })
}
#[inline]
pub(crate) fn cached_on_key_up<S: 'static, F: Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static>(f: F) -> InputKeyFn { cached_key_state::<OnKeyUp, S, F>(f) }

#[cfg(test)]
fn slot_stats(slot: &'static LocalKey<RefCell<ZstCache>>) -> (usize, usize) {
    slot.try_with(|cell| {
        cell.try_borrow()
            .map_or((0, 0), |c| (c.len(), c.overflow.capacity()))
    })
    .unwrap_or((0, 0))
}

#[cfg(test)]
pub(super) fn press_cache_stats() -> (usize, usize) {
    slot_stats(&PRESS_CACHE)
}

#[cfg(test)]
pub(super) fn layout_tx_cache_stats() -> (usize, usize) {
    slot_stats(&LAYOUT_TX_CACHE)
}

#[cfg(test)]
pub(super) fn with_press_cache_borrowed<R>(f: impl FnOnce() -> R) -> R {
    PRESS_CACHE.with(|cell| {
        let _guard = cell.borrow_mut();
        f()
    })
}

#[cfg(test)]
mod tests {
    use rune_core::rest_hooks::run_thread_rest_hooks;

    use super::super::{
        BoolHandler, DragHandler, EditLens, KeyHandler, LayoutHandler, PointerHandler,
        SecretEditLens, TxHandler, WheelHandler,
    };
    use super::*;
    use crate::edit::SecretInput;
    use crate::el::{
        Drag, El, PointerEvent, edit_access, edit_access_opt, el, secret_edit_access,
        secret_edit_access_opt, secret_input, text_input,
    };
    use crate::input::canvas_input::WheelEvent;
    use crate::states::{StateAccess, States};
    use crate::tok::TextStyle;
    use crate::{Key, KeyEvent};

    struct App {
        hits: usize,
        draft: TextEdit,
        secret: SecretInput,
    }

    impl App {
        fn new() -> Self {
            Self {
                hits: 0,
                draft: TextEdit::new(""),
                secret: SecretInput::empty(),
            }
        }
    }

    struct Other {
        hits: usize,
        draft: TextEdit,
        secret: SecretInput,
    }

    impl Other {
        fn new() -> Self {
            Self {
                hits: 0,
                draft: TextEdit::new(""),
                secret: SecretInput::empty(),
            }
        }
    }

    rune_core::tls::thread_local! {
        static TEST_ZST_DROPS: Cell<usize> = const { Cell::new(0) };
    }

    struct DropZst;

    impl Drop for DropZst {
        fn drop(&mut self) {
            TEST_ZST_DROPS.with(|c| c.set(c.get() + 1));
        }
    }

    fn all_cache_stats() -> [(usize, usize); 8] {
        [
            PressFn::cache_stats(),
            LayoutTxFn::cache_stats(),
            EditFn::cache_stats(),
            InputKeyFn::cache_stats(),
            WindowFocusFn::cache_stats(),
            DragFn::cache_stats(),
            PointerFn::cache_stats(),
            WheelFn::cache_stats(),
        ]
    }

    fn assert_pairwise_distinct<T: ?Sized>(items: &[&Rc<T>]) {
        for i in 0..items.len() {
            for j in (i + 1)..items.len() {
                assert!(!Rc::ptr_eq(items[i], items[j]), "entries {i} and {j} aliased");
            }
        }
    }

    fn input_access(node: &El) -> &EditFn {
        node.cold
            .get()
            .and_then(|c| c.input.as_deref())
            .expect("input allocated")
            .access
            .as_ref()
            .expect("access set")
    }

    fn input_submit(node: &El) -> &PressFn {
        node.cold
            .get()
            .and_then(|c| c.input.as_deref())
            .expect("input allocated")
            .submit
            .as_ref()
            .expect("submit set")
    }

    fn app_edit(s: &mut App) -> &mut TextEdit {
        &mut s.draft
    }

    fn app_edit_opt(s: &mut App) -> Option<&mut TextEdit> {
        Some(&mut s.draft)
    }

    fn app_edit_erased(s: StateAccess<'_>) -> &mut TextEdit {
        &mut s.downcast::<App>().draft
    }

    fn app_edit_erased_opt(s: StateAccess<'_>) -> Option<&mut TextEdit> {
        Some(&mut s.downcast::<App>().draft)
    }

    fn other_edit(s: &mut Other) -> &mut TextEdit {
        &mut s.draft
    }

    fn app_secret(s: &mut App) -> &mut SecretInput {
        &mut s.secret
    }

    fn app_secret_opt(s: &mut App) -> Option<&mut SecretInput> {
        Some(&mut s.secret)
    }

    fn app_secret_erased(s: StateAccess<'_>) -> &mut SecretInput {
        &mut s.downcast::<App>().secret
    }

    fn app_secret_erased_opt(s: StateAccess<'_>) -> Option<&mut SecretInput> {
        Some(&mut s.downcast::<App>().secret)
    }

    fn other_secret(s: &mut Other) -> &mut SecretInput {
        &mut s.secret
    }

    fn app_tx(s: &mut App, _: &mut Tx) {
        s.hits += 1;
    }

    fn any_tx(_: &mut Tx) {}

    fn erased_tx(s: StateAccess<'_>, _: &mut Tx) {
        s.downcast::<App>().hits += 2;
    }

    fn app_bool(s: &mut App, on: bool, _: &mut Tx) {
        if on {
            s.hits += 3;
        }
    }

    fn other_bool(s: &mut Other, on: bool, _: &mut Tx) {
        if on {
            s.hits += 1;
        }
    }

    fn any_bool(_: bool, _: &mut Tx) {}

    fn erased_bool(s: StateAccess<'_>, _: bool, _: &mut Tx) {
        s.downcast::<App>().hits += 4;
    }

    fn app_key(s: &mut App, _: &KeyEvent, _: &mut Tx) -> bool {
        s.hits += 5;
        true
    }

    fn any_key(_: &KeyEvent, _: &mut Tx) -> bool {
        false
    }

    fn erased_key(s: StateAccess<'_>, _: &KeyEvent, _: &mut Tx) -> bool {
        s.downcast::<App>().hits += 6;
        true
    }

    fn app_drag(s: &mut App, _: &mut Drag, _: &mut Tx) {
        s.hits += 7;
    }

    fn any_drag(_: &mut Drag, _: &mut Tx) {}

    fn erased_drag(s: StateAccess<'_>, _: &mut Drag, _: &mut Tx) {
        s.downcast::<App>().hits += 8;
    }

    fn app_layout(s: &mut App, _: [f32; 4]) {
        s.hits += 9;
    }

    fn app_layout_tx(s: &mut App, _: [f32; 4], _: &mut Tx) {
        s.hits += 10;
    }

    fn any_layout(_: [f32; 4], _: &mut Tx) {}

    fn erased_layout(s: StateAccess<'_>, _: [f32; 4], _: &mut Tx) {
        s.downcast::<App>().hits += 11;
    }

    fn app_pointer(s: &mut App, _: PointerEvent, _: &mut Tx) {
        s.hits += 12;
    }

    fn any_pointer(_: PointerEvent, _: &mut Tx) {}

    fn erased_pointer(s: StateAccess<'_>, _: PointerEvent, _: &mut Tx) {
        s.downcast::<App>().hits += 13;
    }

    fn app_wheel(s: &mut App, _: WheelEvent, _: &mut Tx) -> bool {
        s.hits += 14;
        true
    }

    fn any_wheel(_: WheelEvent, _: &mut Tx) -> bool {
        false
    }

    fn erased_wheel(s: StateAccess<'_>, _: WheelEvent, _: &mut Tx) -> bool {
        s.downcast::<App>().hits += 15;
        true
    }

    fn make_capturing_edit(n: usize) -> EditLens {
        EditLens::new(edit_access(move |s: &mut App| {
            assert_ne!(n, usize::MAX);
            &mut s.draft
        }))
    }

    fn make_capturing_edit_opt(n: usize) -> EditLens {
        EditLens::new_opt(edit_access_opt(move |s: &mut App| {
            assert_ne!(n, usize::MAX);
            Some(&mut s.draft)
        }))
    }

    fn make_capturing_on_edit(base: &TextEdit, style: TextStyle, n: usize) -> El {
        text_input(base, style).on_edit(edit_access(move |s: &mut App| {
            assert_ne!(n, usize::MAX);
            &mut s.draft
        }))
    }

    fn make_capturing_on_edit_opt(base: &TextEdit, style: TextStyle, n: usize) -> El {
        text_input(base, style).on_edit_opt(edit_access_opt(move |s: &mut App| {
            assert_ne!(n, usize::MAX);
            Some(&mut s.draft)
        }))
    }

    fn make_capturing_submit(base: &TextEdit, style: TextStyle, n: usize) -> El {
        text_input(base, style).on_submit(move |s: &mut App, _| s.hits += n)
    }

    fn make_capturing_secret(n: usize) -> SecretEditLens {
        SecretEditLens::new(secret_edit_access(move |s: &mut App| {
            assert_ne!(n, usize::MAX);
            &mut s.secret
        }))
    }

    fn make_capturing_secret_opt(n: usize) -> SecretEditLens {
        SecretEditLens::new_opt(secret_edit_access_opt(move |s: &mut App| {
            assert_ne!(n, usize::MAX);
            Some(&mut s.secret)
        }))
    }

    fn make_capturing_bool(n: usize) -> BoolHandler {
        BoolHandler::new(move |s: &mut App, _, _| s.hits += n)
    }

    fn make_capturing_key(n: usize) -> KeyHandler {
        KeyHandler::new(move |s: &mut App, _, _| {
            s.hits += n;
            true
        })
    }

    fn make_capturing_drag(n: usize) -> DragHandler {
        DragHandler::new(move |s: &mut App, _, _| s.hits += n)
    }

    fn make_capturing_layout(n: usize) -> LayoutHandler {
        LayoutHandler::new(move |s: &mut App, _, _| s.hits += n)
    }

    fn make_capturing_pointer(n: usize) -> PointerHandler {
        PointerHandler::new(move |s: &mut App, _, _| s.hits += n)
    }

    fn make_capturing_wheel(n: usize) -> WheelHandler {
        WheelHandler::new(move |s: &mut App, _, _| {
            s.hits += n;
            true
        })
    }

    fn make_drop_edit() -> EditLens {
        let g = DropZst;
        EditLens::new(edit_access(move |s: &mut App| {
            let _ = &g;
            &mut s.draft
        }))
    }

    fn make_drop_secret() -> SecretEditLens {
        let g = DropZst;
        SecretEditLens::new(secret_edit_access(move |s: &mut App| {
            let _ = &g;
            &mut s.secret
        }))
    }

    fn make_drop_bool() -> BoolHandler {
        let g = DropZst;
        BoolHandler::new(move |_: &mut App, _, _| {
            let _ = &g;
        })
    }

    fn make_drop_key() -> KeyHandler {
        let g = DropZst;
        KeyHandler::new(move |_: &mut App, _, _| {
            let _ = &g;
            false
        })
    }

    fn make_drop_drag() -> DragHandler {
        let g = DropZst;
        DragHandler::new(move |_: &mut App, _, _| {
            let _ = &g;
        })
    }

    fn make_drop_layout() -> LayoutHandler {
        let g = DropZst;
        LayoutHandler::new(move |_: &mut App, _, _| {
            let _ = &g;
        })
    }

    fn make_drop_pointer() -> PointerHandler {
        let g = DropZst;
        PointerHandler::new(move |_: &mut App, _, _| {
            let _ = &g;
        })
    }

    fn make_drop_wheel() -> WheelHandler {
        let g = DropZst;
        WheelHandler::new(move |_: &mut App, _, _| {
            let _ = &g;
            false
        })
    }

    fn make_drop_submit(base: &TextEdit, style: TextStyle) -> El {
        let g = DropZst;
        text_input(base, style).on_submit(move |_: &mut App, _| {
            let _ = &g;
        })
    }

    #[test]
    fn all_cached_handles_and_setters_share_rc_and_drain_on_rest() {
        clear_caches();
        assert_eq!(all_cache_stats(), [(0, 0); 8]);

        let base = TextEdit::new("");
        let sec = SecretInput::empty();
        let style = TextStyle::new(14.0, 400.0);

        // TxHandler::any and from_erased
        let tx_a1 = TxHandler::any(any_tx);
        let tx_a2 = TxHandler::any(any_tx);
        let tx_e1 = TxHandler::from_erased(erased_tx);
        let tx_e2 = TxHandler::from_erased(erased_tx);
        let tx_n1 = TxHandler::new(app_tx);
        assert!(tx_a1.ptr_eq(&tx_a2));
        assert!(tx_e1.ptr_eq(&tx_e2));
        assert_pairwise_distinct(&[&tx_a1.0, &tx_e1.0, &tx_n1.0]);

        // EditLens & SecretEditLens constructors
        let e_n1 = EditLens::new(app_edit);
        let e_n2 = EditLens::new(app_edit);
        let e_o1 = EditLens::new_opt(app_edit_opt);
        let e_o2 = EditLens::new_opt(app_edit_opt);
        let e_e1 = EditLens::from_erased(app_edit_erased);
        let e_e2 = EditLens::from_erased(app_edit_erased);
        let e_eo1 = EditLens::from_erased_opt(app_edit_erased_opt);
        let e_eo2 = EditLens::from_erased_opt(app_edit_erased_opt);
        let e_other = EditLens::new(other_edit);
        assert!(e_n1.ptr_eq(&e_n2));
        assert!(e_o1.ptr_eq(&e_o2));
        assert!(e_e1.ptr_eq(&e_e2));
        assert!(e_eo1.ptr_eq(&e_eo2));

        let s_n1 = SecretEditLens::new(app_secret);
        let s_n2 = SecretEditLens::new(app_secret);
        let s_o1 = SecretEditLens::new_opt(app_secret_opt);
        let s_o2 = SecretEditLens::new_opt(app_secret_opt);
        let s_e1 = SecretEditLens::from_erased(app_secret_erased);
        let s_e2 = SecretEditLens::from_erased(app_secret_erased);
        let s_eo1 = SecretEditLens::from_erased_opt(app_secret_erased_opt);
        let s_eo2 = SecretEditLens::from_erased_opt(app_secret_erased_opt);
        let s_other = SecretEditLens::new(other_secret);
        assert!(s_n1.ptr_eq(&s_n2));
        assert!(s_o1.ptr_eq(&s_o2));
        assert!(s_e1.ptr_eq(&s_e2));
        assert!(s_eo1.ptr_eq(&s_eo2));

        // El::on_secret_edit / on_secret_edit_opt delegate to SecretEditLens::{new, new_opt}
        let sec_el1 = secret_input(&sec, style).on_secret_edit(app_secret);
        let sec_el2 = secret_input(&sec, style).on_secret_edit_opt(app_secret_opt);
        assert!(Rc::ptr_eq(input_access(&sec_el1), &s_n1.0));
        assert!(Rc::ptr_eq(input_access(&sec_el2), &s_o1.0));

        // El::on_edit / on_edit_opt / on_submit
        let f_e1 = text_input(&base, style).on_edit(app_edit);
        let f_e2 = text_input(&base, style).on_edit(app_edit);
        let f_eo1 = text_input(&base, style).on_edit_opt(app_edit_opt);
        let f_eo2 = text_input(&base, style).on_edit_opt(app_edit_opt);
        let f_s1 = text_input(&base, style).on_submit(app_tx);
        let f_s2 = text_input(&base, style).on_submit(app_tx);
        assert!(Rc::ptr_eq(input_access(&f_e1), input_access(&f_e2)));
        assert!(Rc::ptr_eq(input_access(&f_eo1), input_access(&f_eo2)));
        assert!(Rc::ptr_eq(input_submit(&f_s1), input_submit(&f_s2)));
        assert_pairwise_distinct(&[
            &e_n1.0,
            &e_o1.0,
            &e_e1.0,
            &e_eo1.0,
            &e_other.0,
            &s_n1.0,
            &s_o1.0,
            &s_e1.0,
            &s_eo1.0,
            &s_other.0,
            input_access(&f_e1),
            input_access(&f_eo1),
        ]);

        // BoolHandler / KeyHandler / DragHandler / LayoutHandler / PointerHandler / WheelHandler
        let b_n1 = BoolHandler::new(app_bool);
        let b_n2 = BoolHandler::new(app_bool);
        let b_a1 = BoolHandler::any(any_bool);
        let b_a2 = BoolHandler::any(any_bool);
        let b_e1 = BoolHandler::from_erased(erased_bool);
        let b_e2 = BoolHandler::from_erased(erased_bool);
        let b_o = BoolHandler::new(other_bool);
        assert!(b_n1.ptr_eq(&b_n2));
        assert!(b_a1.ptr_eq(&b_a2));
        assert!(b_e1.ptr_eq(&b_e2));
        assert_pairwise_distinct(&[&b_n1.0, &b_a1.0, &b_e1.0, &b_o.0]);

        let k_n1 = KeyHandler::new(app_key);
        let k_n2 = KeyHandler::new(app_key);
        let k_a1 = KeyHandler::any(any_key);
        let k_a2 = KeyHandler::any(any_key);
        let k_e1 = KeyHandler::from_erased(erased_key);
        let k_e2 = KeyHandler::from_erased(erased_key);
        assert!(k_n1.ptr_eq(&k_n2));
        assert!(k_a1.ptr_eq(&k_a2));
        assert!(k_e1.ptr_eq(&k_e2));
        assert_pairwise_distinct(&[&k_n1.0, &k_a1.0, &k_e1.0]);

        // observers.rs menu key setters delegate to KeyHandler::new
        let mk = el()
            .on_menu_bar_key(app_key)
            .on_menu_shortcut(app_key)
            .on_menu_shortcut_fallback(app_key);
        let mkh = mk.handlers.get().expect("handlers allocated");
        assert!(Rc::ptr_eq(mkh.menu_bar_key.as_ref().expect("set"), &k_n1.0));
        assert!(Rc::ptr_eq(mkh.menu_shortcut.as_ref().expect("set"), &k_n1.0));
        assert!(Rc::ptr_eq(
            mkh.menu_shortcut_fallback.as_ref().expect("set"),
            &k_n1.0
        ));

        let d_n1 = DragHandler::new(app_drag);
        let d_n2 = DragHandler::new(app_drag);
        let d_a1 = DragHandler::any(any_drag);
        let d_a2 = DragHandler::any(any_drag);
        let d_e1 = DragHandler::from_erased(erased_drag);
        let d_e2 = DragHandler::from_erased(erased_drag);
        assert!(d_n1.ptr_eq(&d_n2));
        assert!(d_a1.ptr_eq(&d_a2));
        assert!(d_e1.ptr_eq(&d_e2));
        assert_pairwise_distinct(&[&d_n1.0, &d_a1.0, &d_e1.0]);

        let l_n1 = LayoutHandler::new(app_layout_tx);
        let l_n2 = LayoutHandler::new(app_layout_tx);
        let l_a1 = LayoutHandler::any(any_layout);
        let l_a2 = LayoutHandler::any(any_layout);
        let l_e1 = LayoutHandler::from_erased(erased_layout);
        let l_e2 = LayoutHandler::from_erased(erased_layout);
        assert!(l_n1.ptr_eq(&l_n2));
        assert!(l_a1.ptr_eq(&l_a2));
        assert!(l_e1.ptr_eq(&l_e2));
        assert_pairwise_distinct(&[&l_n1.0, &l_a1.0, &l_e1.0]);

        let p_n1 = PointerHandler::new(app_pointer);
        let p_n2 = PointerHandler::new(app_pointer);
        let p_a1 = PointerHandler::any(any_pointer);
        let p_a2 = PointerHandler::any(any_pointer);
        let p_e1 = PointerHandler::from_erased(erased_pointer);
        let p_e2 = PointerHandler::from_erased(erased_pointer);
        assert!(p_n1.ptr_eq(&p_n2));
        assert!(p_a1.ptr_eq(&p_a2));
        assert!(p_e1.ptr_eq(&p_e2));
        assert_pairwise_distinct(&[&p_n1.0, &p_a1.0, &p_e1.0]);

        let w_n1 = WheelHandler::new(app_wheel);
        let w_n2 = WheelHandler::new(app_wheel);
        let w_a1 = WheelHandler::any(any_wheel);
        let w_a2 = WheelHandler::any(any_wheel);
        let w_e1 = WheelHandler::from_erased(erased_wheel);
        let w_e2 = WheelHandler::from_erased(erased_wheel);
        assert!(w_n1.ptr_eq(&w_n2));
        assert!(w_a1.ptr_eq(&w_a2));
        assert!(w_e1.ptr_eq(&w_e2));
        assert_pairwise_distinct(&[&w_n1.0, &w_a1.0, &w_e1.0]);

        // layout_watch.rs setters cache and stay pairwise disjoint
        let lw1 = el()
            .on_layout(app_layout)
            .on_screen_layout(app_layout)
            .on_drawn_layout(app_layout)
            .on_visible(app_bool)
            .on_mount(app_tx)
            .on_unmount(app_tx);
        let lw2 = el()
            .on_layout(app_layout)
            .on_screen_layout(app_layout)
            .on_drawn_layout(app_layout)
            .on_visible(app_bool)
            .on_mount(app_tx)
            .on_unmount(app_tx);
        let h1 = lw1.handlers.get().expect("handlers");
        let h2 = lw2.handlers.get().expect("handlers");
        let on_lay = h1.on_layout.as_ref().expect("set");
        let on_scr = h1.on_screen_layout.as_ref().expect("set");
        let on_drw = h1.on_drawn_layout.as_ref().expect("set");
        let on_vis = h1.on_visible.as_ref().expect("set");
        let on_mnt = h1.on_mount.as_ref().expect("set");
        let on_umt = h1.on_unmount.as_ref().expect("set");
        assert!(Rc::ptr_eq(on_lay, h2.on_layout.as_ref().expect("set")));
        assert!(Rc::ptr_eq(on_scr, h2.on_screen_layout.as_ref().expect("set")));
        assert!(Rc::ptr_eq(on_drw, h2.on_drawn_layout.as_ref().expect("set")));
        assert!(Rc::ptr_eq(on_vis, h2.on_visible.as_ref().expect("set")));
        assert!(Rc::ptr_eq(on_mnt, h2.on_mount.as_ref().expect("set")));
        assert!(Rc::ptr_eq(on_umt, h2.on_unmount.as_ref().expect("set")));
        assert_pairwise_distinct(&[on_lay, on_scr, on_drw]);
        assert!(!Rc::ptr_eq(on_vis, &b_n1.0));
        assert_pairwise_distinct(&[&tx_n1.0, input_submit(&f_s1), on_mnt, on_umt]);

        let ltx1 = el().on_layout_tx(app_layout_tx);
        let ltx2 = el().on_layout_tx(app_layout_tx);
        let cltx1 = el().chain_on_layout_tx(app_layout_tx);
        let cltx2 = el().chain_on_layout_tx(app_layout_tx);
        let dtx1 = el().on_drawn_layout_tx(app_layout_tx);
        let cdtx1 = el().chain_on_drawn_layout_tx(app_layout_tx);
        let cdtx2 = el().chain_on_drawn_layout_tx(app_layout_tx);
        let r_ltx = ltx1.handlers.get().unwrap().on_layout.as_ref().unwrap();
        let r_cltx = cltx1.handlers.get().unwrap().on_layout.as_ref().unwrap();
        let r_dtx = dtx1.handlers.get().unwrap().on_drawn_layout.as_ref().unwrap();
        let r_cdtx = cdtx1.handlers.get().unwrap().on_drawn_layout.as_ref().unwrap();
        assert!(Rc::ptr_eq(r_ltx, ltx2.handlers.get().unwrap().on_layout.as_ref().unwrap()));
        assert!(Rc::ptr_eq(r_cltx, cltx2.handlers.get().unwrap().on_layout.as_ref().unwrap()));
        assert!(Rc::ptr_eq(r_cdtx, cdtx2.handlers.get().unwrap().on_drawn_layout.as_ref().unwrap()));
        assert_pairwise_distinct(&[r_ltx, r_cltx, r_dtx, r_cdtx, &l_n1.0]);

        let la1 = el().on_layout_any(any_layout);
        let la2 = el().on_layout_any(any_layout);
        let lae1 = el().on_layout_any_exact(any_layout);
        let lae2 = el().on_layout_any_exact(any_layout);
        let r_la = la1.handlers.get().unwrap().on_layout.as_ref().unwrap();
        let r_lae = lae1.handlers.get().unwrap().on_layout.as_ref().unwrap();
        assert!(Rc::ptr_eq(r_la, la2.handlers.get().unwrap().on_layout.as_ref().unwrap()));
        assert!(Rc::ptr_eq(r_lae, lae2.handlers.get().unwrap().on_layout.as_ref().unwrap()));
        assert_pairwise_distinct(&[r_la, r_lae, &l_a1.0]);

        let va1 = el().on_visible_any(any_bool);
        let va2 = el().on_visible_any(any_bool);
        let r_va = va1.handlers.get().unwrap().on_visible.as_ref().unwrap();
        assert!(Rc::ptr_eq(r_va, va2.handlers.get().unwrap().on_visible.as_ref().unwrap()));
        assert!(!Rc::ptr_eq(r_va, &b_a1.0));

        // Same (Tag, F) with different S stays distinct
        let same_tf_a = cached_edit::<EditNew, App, _>(app_edit, |f| -> EditFn {
            Rc::new(edit_fn(move |s| Some(f(downcast::<App>(s)))))
        });
        let same_tf_b = cached_edit::<EditNew, Other, _>(app_edit, |f| -> EditFn {
            Rc::new(edit_fn(move |s| Some(f(downcast::<App>(s)))))
        });
        assert!(Rc::ptr_eq(&same_tf_a, &e_n1.0));
        assert!(!Rc::ptr_eq(&same_tf_a, &same_tf_b));

        // Sanity-invoke cached handlers
        let mut app = App::new();
        let mut tx = Tx::default();
        assert!(e_n1.try_call(StateAccess::new(States::one(&mut app))).is_some());
        assert!(e_o1.try_call(StateAccess::new(States::one(&mut app))).is_some());
        assert!(e_e1.try_call(StateAccess::new(States::one(&mut app))).is_some());
        assert!(e_eo1.try_call(StateAccess::new(States::one(&mut app))).is_some());
        b_n1.call(StateAccess::new(States::one(&mut app)), true, &mut tx);
        assert!(k_n1.call(
            StateAccess::new(States::one(&mut app)),
            &KeyEvent::from(Key::Enter),
            &mut tx,
        ));
        l_n1.call(StateAccess::new(States::one(&mut app)), [0.0; 4], &mut tx);
        p_n1.call(
            StateAccess::new(States::one(&mut app)),
            PointerEvent::default(),
            &mut tx,
        );
        assert!(w_n1.call(
            StateAccess::new(States::one(&mut app)),
            WheelEvent::default(),
            &mut tx,
        ));
        (input_submit(&f_s1))(States::one(&mut app), &mut tx);
        assert_eq!(app.hits, 3 + 5 + 10 + 12 + 14 + 1);

        let mut other = Other::new();
        assert!(e_other.try_call(StateAccess::new(States::one(&mut other))).is_some());
        b_o.call(StateAccess::new(States::one(&mut other)), true, &mut tx);
        assert_eq!(other.hits, 1);

        // Capturing closures bypass every cache
        assert!(!make_capturing_edit(1).ptr_eq(&make_capturing_edit(1)));
        assert!(!make_capturing_edit_opt(1).ptr_eq(&make_capturing_edit_opt(1)));
        assert!(!make_capturing_secret(1).ptr_eq(&make_capturing_secret(1)));
        assert!(!make_capturing_secret_opt(1).ptr_eq(&make_capturing_secret_opt(1)));
        assert!(!make_capturing_bool(1).ptr_eq(&make_capturing_bool(1)));
        assert!(!make_capturing_key(1).ptr_eq(&make_capturing_key(1)));
        assert!(!make_capturing_drag(1).ptr_eq(&make_capturing_drag(1)));
        assert!(!make_capturing_layout(1).ptr_eq(&make_capturing_layout(1)));
        assert!(!make_capturing_pointer(1).ptr_eq(&make_capturing_pointer(1)));
        assert!(!make_capturing_wheel(1).ptr_eq(&make_capturing_wheel(1)));
        assert!(!Rc::ptr_eq(
            input_access(&make_capturing_on_edit(&base, style, 7)),
            input_access(&make_capturing_on_edit(&base, style, 7)),
        ));
        assert!(!Rc::ptr_eq(
            input_access(&make_capturing_on_edit_opt(&base, style, 7)),
            input_access(&make_capturing_on_edit_opt(&base, style, 7)),
        ));
        assert!(!Rc::ptr_eq(
            input_submit(&make_capturing_submit(&base, style, 7)),
            input_submit(&make_capturing_submit(&base, style, 7)),
        ));

        // All 8 caches are populated, and rest() drains every cache and overflow capacity to 0
        assert!(all_cache_stats().iter().all(|&(len, _)| len > 0));
        run_thread_rest_hooks();
        assert_eq!(all_cache_stats(), [(0, 0); 8]);

        // Re-populating after rest() allocates fresh `Rc`s, re-caches them, and clear_caches() drains
        let e_after_1 = EditLens::new(app_edit);
        let e_after_2 = EditLens::new(app_edit);
        assert!(!e_n1.ptr_eq(&e_after_1));
        assert!(e_after_1.ptr_eq(&e_after_2));
        let _ = (
            TxHandler::any(any_tx),
            LayoutHandler::any(any_layout),
            e_after_1,
            KeyHandler::any(any_key),
            BoolHandler::any(any_bool),
            DragHandler::any(any_drag),
            PointerHandler::any(any_pointer),
            WheelHandler::any(any_wheel),
        );
        assert!(all_cache_stats().iter().all(|&(len, _)| len == 1));
        clear_caches();
        assert_eq!(all_cache_stats(), [(0, 0); 8]);
    }

    #[test]
    fn drop_zsts_bypass_all_caches_and_drop_promptly() {
        clear_caches();
        assert_eq!(std::mem::size_of::<DropZst>(), 0);
        assert!(std::mem::needs_drop::<DropZst>());

        let base = TextEdit::new("");
        let style = TextStyle::new(14.0, 400.0);
        TEST_ZST_DROPS.with(|c| c.set(0));
        {
            assert!(!make_drop_edit().ptr_eq(&make_drop_edit()));
            assert!(!make_drop_secret().ptr_eq(&make_drop_secret()));
            assert!(!make_drop_bool().ptr_eq(&make_drop_bool()));
            assert!(!make_drop_key().ptr_eq(&make_drop_key()));
            assert!(!make_drop_drag().ptr_eq(&make_drop_drag()));
            assert!(!make_drop_layout().ptr_eq(&make_drop_layout()));
            assert!(!make_drop_pointer().ptr_eq(&make_drop_pointer()));
            assert!(!make_drop_wheel().ptr_eq(&make_drop_wheel()));
            let s1 = make_drop_submit(&base, style);
            let s2 = make_drop_submit(&base, style);
            assert!(!Rc::ptr_eq(input_submit(&s1), input_submit(&s2)));
        }
        assert_eq!(TEST_ZST_DROPS.with(Cell::get), 18);
        assert_eq!(all_cache_stats(), [(0, 0); 8]);
    }
}
