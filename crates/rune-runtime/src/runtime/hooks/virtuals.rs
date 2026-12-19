//! Lazy `OnceLock` dispatch table for virtualized list / row / column / grid / item windowing,
//! measurement, and per-frame visibility/scroll stepping (`El::virtualize`, `El::virtual_rows*`,
//! `El::virtual_cols*`, `El::virtual_grid*`, `El::virtual_items`).
//!
//! When an application never constructs a virtualized element, Thin LTO folds
//! `VIRTUAL_HOOK.get()` to `None` and dead-strips `commit/measure/virtuals.rs`,
//! `runtime/virtual_list/*`, and `runtime/virtual_items/*` from `commit/measure.rs` and
//! `frame/step.rs` automatically with zero feature-flag friction. When the `virtual-list`
//! feature is disabled outside unit-test builds, `VIRTUAL_HOOK` is omitted and `virtuals()`
//! unconditionally returns `None`.

#![cfg_attr(
    not(any(feature = "virtual-list", test)),
    allow(dead_code, unused_imports)
)]

use super::HookSlot;
use crate::el::{El, ElFlags, Tx};
use crate::runtime::commit::Measurement;
use crate::runtime::commit::measure::virtuals::ScrollCtx;
use crate::runtime::types::Node;
use crate::runtime::{AppDriver, HashMap, RuntimeCore};

/// Dispatch table for virtual list and virtual item windowing, measurement, and frame stepping.
#[allow(clippy::type_complexity)]
#[doc(hidden)] pub struct VirtualHooks {
    #[doc(hidden)] pub window_tree: fn(
        &mut Measurement<'_>,
        &mut El,
        &str,
        usize,
        Option<ScrollCtx<'_>>,
        &Tx,
        bool,
        (f32, f32),
        bool,
        bool,
        bool,
        bool,
        bool,
        Option<&str>,
        bool,
        bool,
        bool,
    ),
    #[doc(hidden)] pub window_tree_inner: fn(
        &mut Measurement<'_>,
        &mut El,
        &str,
        usize,
        Option<ScrollCtx<'_>>,
        &Tx,
        bool,
        (f32, f32),
        bool,
        bool,
        bool,
        bool,
        bool,
        Option<&str>,
        bool,
        bool,
        bool,
        crate::el::Flow,
    ),
    #[doc(hidden)] pub measure_virtuals:
        fn(&mut Measurement<'_>, &[Node], &crate::runtime::LayoutEngine, bool, Option<&Tx>) -> bool,
    #[doc(hidden)] pub frame_begins:
        fn(&mut HashMap<String, crate::el::virtual_list::VirtualList>),
    #[doc(hidden)] pub report_visible_rows: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)] pub queue_reveal_selected: fn(&mut RuntimeCore, &mut Tx, bool),
    #[doc(hidden)] pub virtual_window_changed: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub commit_virtual_scroll: fn(&mut RuntimeCore, &mut dyn AppDriver, &Tx),
    #[doc(hidden)] pub deliver_visible_rows:
        fn(&mut RuntimeCore, &mut dyn AppDriver, &Tx, u64, bool),
    #[doc(hidden)] pub virtual_filling: fn(&mut RuntimeCore) -> bool,
}

#[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
static VIRTUAL_HOOK: HookSlot<VirtualHooks> = HookSlot::new();

#[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
#[allow(clippy::too_many_arguments)]
fn window_tree_fn(
    m: &mut Measurement<'_>,
    el: &mut El,
    parent: &str,
    index: usize,
    scroll: Option<ScrollCtx<'_>>,
    tx: &Tx,
    force_all: bool,
    bounds_xy: (f32, f32),
    inert: bool,
    disabled: bool,
    selection_off: bool,
    freeze_while_selected: bool,
    in_secure: bool,
    group: Option<&str>,
    parent_sx: bool,
    keep_windows: bool,
    in_region: bool,
) {
    m.window_tree_impl(
        el,
        parent,
        index,
        scroll,
        tx,
        force_all,
        bounds_xy,
        inert,
        disabled,
        selection_off,
        freeze_while_selected,
        in_secure,
        group,
        parent_sx,
        keep_windows,
        in_region,
    );
}

#[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
#[allow(clippy::too_many_arguments)]
fn window_tree_inner_fn(
    m: &mut Measurement<'_>,
    el: &mut El,
    parent: &str,
    index: usize,
    scroll: Option<ScrollCtx<'_>>,
    tx: &Tx,
    force_all: bool,
    bounds_xy: (f32, f32),
    inert: bool,
    disabled: bool,
    selection_off: bool,
    freeze_while_selected: bool,
    in_secure: bool,
    group: Option<&str>,
    parent_sx: bool,
    keep_windows: bool,
    in_region: bool,
    parent_flow: crate::el::Flow,
) {
    m.window_tree_inner_impl(
        el,
        parent,
        index,
        scroll,
        tx,
        force_all,
        bounds_xy,
        inert,
        disabled,
        selection_off,
        freeze_while_selected,
        in_secure,
        group,
        parent_sx,
        keep_windows,
        in_region,
        parent_flow,
    );
}

#[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
fn measure_virtuals_fn(
    m: &mut Measurement<'_>,
    nodes: &[Node],
    taffy: &crate::runtime::LayoutEngine,
    pin_bottom: bool,
    tx: Option<&Tx>,
) -> bool {
    m.measure_virtuals_impl(nodes, taffy, pin_bottom, tx)
}

#[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
fn virtual_frame_begins_impl(
    virtuals: &mut HashMap<String, crate::el::virtual_list::VirtualList>,
) {
    for v in virtuals.values_mut() {
        v.frame_begins();
    }
}

#[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
#[cold]
#[inline(never)]
fn register_virtual_cold() {
    rune_core::render_used::mark_layer_isolation();
    VIRTUAL_HOOK.register(VirtualHooks {
        window_tree: window_tree_fn,
        window_tree_inner: window_tree_inner_fn,
        measure_virtuals: measure_virtuals_fn,
        frame_begins: virtual_frame_begins_impl,
        report_visible_rows: RuntimeCore::report_visible_rows_impl,
        queue_reveal_selected: RuntimeCore::queue_reveal_selected_impl,
        virtual_window_changed: RuntimeCore::virtual_window_changed_impl,
        commit_virtual_scroll: RuntimeCore::commit_virtual_scroll_impl,
        deliver_visible_rows: RuntimeCore::deliver_visible_rows_impl,
        virtual_filling: RuntimeCore::virtual_filling_impl,
    });
}

/// Returns the registered virtual-list/items hooks, or `None` if no virtualized element has been
/// constructed in this process.
#[inline(always)]
#[doc(hidden)] pub fn virtuals() -> Option<&'static VirtualHooks> {
    #[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
    {
        if let Some(h) = VIRTUAL_HOOK.get() {
            return Some(h);
        }
        if crate::el::used::USED_VIRTUAL.load(std::sync::atomic::Ordering::Relaxed) {
            register_virtual_cold();
            return VIRTUAL_HOOK.get();
        }
    }
    None
}

#[inline]
#[doc(hidden)] pub fn virtual_frame_begins(
    map: &mut HashMap<String, crate::el::virtual_list::VirtualList>,
) {
    if map.is_empty() {
        return;
    }
    let Some(h) = virtuals() else {
        #[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
        debug_assert!(
            false,
            "virtual_frame_begins dispatched with active virtual lists without virtual hook registered"
        );
        return;
    };
    (h.frame_begins)(map);
}

impl Measurement<'_> {
    #[allow(clippy::too_many_arguments)]
    #[inline]
    #[doc(hidden)] pub fn window_tree(
        &mut self,
        el: &mut El,
        parent: &str,
        index: usize,
        scroll: Option<ScrollCtx<'_>>,
        tx: &Tx,
        force_all: bool,
        bounds_xy: (f32, f32),
        inert: bool,
        disabled: bool,
        selection_off: bool,
        freeze_while_selected: bool,
        in_secure: bool,
        group: Option<&str>,
        parent_sx: bool,
        keep_windows: bool,
        in_region: bool,
    ) {
        if !el.flags.has(ElFlags::HAS_VIRTUAL) {
            return;
        }
        let Some(h) = virtuals() else {
            #[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
            debug_assert!(
                false,
                "window_tree dispatched on virtual element without virtual hook registered"
            );
            return;
        };
        (h.window_tree)(
            self,
            el,
            parent,
            index,
            scroll,
            tx,
            force_all,
            bounds_xy,
            inert,
            disabled,
            selection_off,
            freeze_while_selected,
            in_secure,
            group,
            parent_sx,
            keep_windows,
            in_region,
        );
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    #[doc(hidden)] pub fn window_tree_inner(
        &mut self,
        el: &mut El,
        parent: &str,
        index: usize,
        scroll: Option<ScrollCtx<'_>>,
        tx: &Tx,
        force_all: bool,
        bounds_xy: (f32, f32),
        inert: bool,
        disabled: bool,
        selection_off: bool,
        freeze_while_selected: bool,
        in_secure: bool,
        group: Option<&str>,
        parent_sx: bool,
        keep_windows: bool,
        in_region: bool,
        parent_flow: crate::el::Flow,
    ) {
        if !el.flags.has(ElFlags::HAS_VIRTUAL) {
            return;
        }
        let Some(h) = virtuals() else {
            #[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
            debug_assert!(
                false,
                "window_tree_inner dispatched on virtual element without virtual hook registered"
            );
            return;
        };
        (h.window_tree_inner)(
            self,
            el,
            parent,
            index,
            scroll,
            tx,
            force_all,
            bounds_xy,
            inert,
            disabled,
            selection_off,
            freeze_while_selected,
            in_secure,
            group,
            parent_sx,
            keep_windows,
            in_region,
            parent_flow,
        );
    }

    #[inline]
    #[doc(hidden)] pub fn measure_virtuals(
        &mut self,
        nodes: &[Node],
        taffy: &crate::runtime::LayoutEngine,
        pin_bottom: bool,
        tx: Option<&Tx>,
    ) -> bool {
        let Some(h) = virtuals() else {
            #[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
            debug_assert!(
                self.virtuals.is_empty(),
                "measure_virtuals dispatched with active virtual lists without virtual hook registered"
            );
            return false;
        };
        (h.measure_virtuals)(self, nodes, taffy, pin_bottom, tx)
    }
}

impl RuntimeCore {
    #[inline]
    #[doc(hidden)] pub fn report_visible_rows(&mut self) -> bool {
        let Some(h) = virtuals() else {
            #[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
            debug_assert!(
                self.commit.virtuals.is_empty(),
                "report_visible_rows dispatched with active virtual lists without virtual hook registered"
            );
            return false;
        };
        (h.report_visible_rows)(self)
    }

    #[inline]
    #[doc(hidden)] pub fn queue_reveal_selected(&mut self, tx: &mut Tx, pointer_hover: bool) {
        let Some(h) = virtuals() else {
            #[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
            debug_assert!(
                self.commit.virtuals.is_empty(),
                "queue_reveal_selected dispatched with active virtual lists without virtual hook registered"
            );
            return;
        };
        (h.queue_reveal_selected)(self, tx, pointer_hover);
    }

    #[inline]
    #[doc(hidden)] pub fn virtual_window_changed(&self) -> bool {
        let Some(h) = virtuals() else {
            #[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
            debug_assert!(
                self.commit.virtuals.is_empty() && self.commit.virtual_items.is_empty(),
                "virtual_window_changed dispatched with active virtuals without virtual hook registered"
            );
            return false;
        };
        (h.virtual_window_changed)(self)
    }

    #[inline]
    #[doc(hidden)] pub fn commit_virtual_scroll(&mut self, app: &mut dyn AppDriver, tx: &Tx) {
        let Some(h) = virtuals() else {
            #[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
            debug_assert!(
                false,
                "commit_virtual_scroll dispatched without virtual hook registered"
            );
            return;
        };
        (h.commit_virtual_scroll)(self, app, tx);
    }

    #[inline]
    #[doc(hidden)] pub fn deliver_visible_rows(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &Tx,
        commits0: u64,
        pointer_hover: bool,
    ) {
        let Some(h) = virtuals() else {
            #[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
            debug_assert!(
                self.commit.virtuals.is_empty(),
                "deliver_visible_rows dispatched with active virtual lists without virtual hook registered"
            );
            return;
        };
        (h.deliver_visible_rows)(self, app, tx, commits0, pointer_hover);
    }

    #[inline]
    #[doc(hidden)] pub fn virtual_filling(&mut self) -> bool {
        let Some(h) = virtuals() else {
            #[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
            debug_assert!(
                self.commit.virtuals.is_empty(),
                "virtual_filling dispatched with active virtual lists without virtual hook registered"
            );
            return false;
        };
        (h.virtual_filling)(self)
    }
}
