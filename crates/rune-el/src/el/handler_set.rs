//! Event, gesture, layout-watch and pointer-feedback handlers shared by `El` and `Node` behind
//! `Cold<Handlers>`, so elements without callbacks pay one pointer.
//!
//! Three-tier layout for element handlers:
//! - Tier 1: hot press/hover/cursor callbacks inline in `Handlers` (`<= 128 B` on 64-bit).
//! - Tier 2: common desktop interactive callbacks (double/middle press, focus, pointer move,
//!   escape, hover delay, layout, visibility) boxed behind `Handlers::mid: Cold<HandlersMid>`
//!   (`<= 176 B` on 64-bit).
//! - Tier 3: rare drag/wheel/key/modal/drop/scroll/clipboard observers boxed behind
//!   `HandlersMid::rare: Cold<HandlersRare>` with zero-allocation auto-deref reads.
use std::cell::RefCell;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

use crate::cold::{Cold, Empty};
use crate::el::visuals::slot::{
    COLD_POOL_GAUGE, ColdRcPool, clear_cold_rc_pool, park_cold_rc, pop_cold_rc, trim_cold_rc_pool,
};
use crate::el::{
    A11yActionFn, A11yTextActionFn, AnimCompleteFn, AnyPressFn, AtBottomFn, BackGestureFn, Cursor, DragActionFn, DragEndFn, DragFn,
    DragOutFn, DropSpec, InputKeyFn, LanguagesFn, LayoutTxFn, MagicTapFn, ModalSpec, PasteFn,
    PointerFn, PointerMotionFn, PressFn, ScrollOffsetFn, ScrollOffsetTxFn, ScrollSnapFn,
    SelectionChangeFn,
    SelectionCopy, SelectionDragImageFn, SelectionMenuBuildFn, SelectionMenuPickFn, SystemContextMenuActionFn,
    SystemContextMenuBuildFn, VirtualDocumentCopy,
    VisibleRowsDetailFn, VisibleRowsFn, WindowFocusFn,
};

/// One custom accessibility action registered via [`crate::El::a11y_action`].
#[derive(Clone)]
#[doc(hidden)] pub struct CustomA11yAction {
    pub id: String,
    pub label: String,
    pub handler: PressFn,
}

/// One pointer-only modifier-chord press handler registered via [`crate::El::on_press_with`].
#[derive(Clone)]
#[doc(hidden)] pub struct ModifiedPress {
    pub mods: crate::Mods,
    pub handler: PressFn,
}

/// Canonical platform-folded chord bitmask for an authored [`crate::Mods`] specification.
#[inline]
#[doc(hidden)] pub fn mod_chord_bits(mods: crate::Mods, platform: crate::KeyPlatform) -> u8 {
    use crate::edit::{ALT, CTRL, PRIMARY, SHIFT, SUPER};
    let mut bits = 0u8;
    if mods.cmd {
        bits |= PRIMARY;
    }
    if mods.ctrl {
        bits |= if platform == crate::KeyPlatform::Mac {
            CTRL
        } else {
            PRIMARY
        };
    }
    if mods.logo {
        bits |= if platform == crate::KeyPlatform::Mac {
            PRIMARY
        } else {
            SUPER
        };
    }
    if mods.alt {
        bits |= ALT;
    }
    if mods.shift {
        bits |= SHIFT;
    }
    bits
}

/// Normalized configuration and callback for [`crate::El::on_intersection`], stored behind
/// `Option<Box<_>>` inside `Cold<HandlersRare>` so elements without one pay one pointer.
#[derive(Clone)]
#[doc(hidden)] pub struct IntersectionObserver {
    pub root: Option<std::rc::Rc<str>>,
    pub root_margin: [f32; 4],
    pub thresholds: std::rc::Rc<[f32]>,
    pub handler: crate::el::layout_watch::IntersectionFn,
}

impl IntersectionObserver {
    #[doc(hidden)] pub fn same_spec(&self, other: &Self) -> bool {
        self.root == other.root
            && self
                .root_margin
                .iter()
                .zip(other.root_margin.iter())
                .all(|(a, b)| a.to_bits() == b.to_bits())
            && self.thresholds.len() == other.thresholds.len()
            && self
                .thresholds
                .iter()
                .zip(other.thresholds.iter())
                .all(|(a, b)| a.to_bits() == b.to_bits())
    }

    #[doc(hidden)] pub fn same(&self, other: &Self) -> bool {
        self.same_spec(other) && std::rc::Rc::ptr_eq(&self.handler, &other.handler)
    }
}

/// How [`crate::El::on_far_from_bottom_if`] and [`crate::El::on_scroll_tail_gap_if`] resolve their
/// distance threshold above the scroll viewport's bottom.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum FarFromBottomBasis {
    /// More than the viewport's own height, and at least `min` points.
    Viewport,
    /// More than the nearest ancestor frame keyed by this string, and at least `min` points.
    Frame(std::rc::Rc<str>),
    /// Strictly more than `margin` points above the bottom, ignoring viewport height.
    Fixed,
}

/// Hot interactive handlers kept inline (`<= 128 B` on 64-bit) so buttons and clickable rows never
/// allocate [`HandlersMid`] or [`HandlersRare`]. Mid and rare fields auto-deref through `mid`.
#[derive(Clone)]
#[doc(hidden)] pub struct Handlers {
    pub mid: Cold<HandlersMid>,
    pub on_press: Option<PressFn>,
    pub on_secondary_press: Option<PointerFn>,
    pub on_hover: Option<PressFn>,
    pub on_hover_change: Option<WindowFocusFn>,
    /// Target `[sx, sy]` press scale (`[1.0, 1.0]` sentinel when unset, keeping `Handlers <= 128 B`).
    pub press_scale: [f32; 2],
    pub press_offset: Option<[f32; 2]>,
    pub cursor: Option<Cursor>,
    /// `El::no_disabled_cursor`: keep the enclosing cursor on a disabled control.
    pub no_disabled_cursor: bool,
    /// `El::press_on_down`.
    pub press_on_down: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Handlers>() <= 128);

impl Deref for Handlers {
    type Target = HandlersMid;
    #[inline(always)]
    fn deref(&self) -> &HandlersMid {
        &self.mid
    }
}

impl DerefMut for Handlers {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut HandlersMid {
        &mut self.mid
    }
}

/// Mid-tier desktop interactive callbacks (`<= 176 B` on 64-bit) boxed behind `Handlers::mid` so
/// rows with double-press, focus, pointer-move, escape, hover-delay, layout, or visibility
/// callbacks never allocate the ~600 B [`HandlersRare`] tail.
#[derive(Clone)]
#[doc(hidden)] pub struct HandlersMid {
    pub rare: Cold<HandlersRare>,
    pub on_double_press: Option<PressFn>,
    /// `El::on_middle_press`.
    pub on_middle_press: Option<PressFn>,
    /// `El::on_focus_change`: this element gained (`true`) or lost (`false`) focus.
    pub on_focus_change: Option<WindowFocusFn>,
    /// `El::on_focus_within_change`: focus entered (`true`) or left (`false`) this element or a descendant.
    pub on_focus_within_change: Option<WindowFocusFn>,
    /// `El::on_pressing_change`: passive press-ownership observer (`true` on press begin,
    /// `false` on release, cancellation, loss of ownership, or unmount).
    pub on_pressing_change: Option<WindowFocusFn>,
    pub on_pointer_move: Option<PointerFn>,
    /// `El::on_escape`: what closes this open surface (a popover) on Escape.
    pub on_escape: Option<PressFn>,
    pub on_layout: Option<LayoutTxFn>,
    /// `El::on_visible`: the element came on screen (`true`) or left it.
    pub on_visible: Option<WindowFocusFn>,
    /// Seconds the pointer must stay inside, then outside, before `on_hover_change` hears it.
    pub hover_delay: [f32; 2],
    /// `El::hover_tracks_bounds`.
    pub hover_tracks_bounds: bool,
    /// `El::wheel_passes_below`.
    pub wheel_passes_below: bool,
    /// `El::on_layout_any_exact`: report any laid-out rect change without the half-point deadband.
    pub on_layout_exact: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<HandlersMid>() <= 176);

impl Deref for HandlersMid {
    type Target = HandlersRare;
    #[inline(always)]
    fn deref(&self) -> &HandlersRare {
        &self.rare
    }
}

impl DerefMut for HandlersMid {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut HandlersRare {
        &mut self.rare
    }
}

/// Rarely set drag, wheel, keyboard-layer, modal, drop, scroll, layout-observer, and clipboard
/// handlers allocated behind `HandlersMid::rare` only when populated.
#[derive(Clone)]
#[doc(hidden)] pub struct HandlersRare {
    pub on_a11y_action: Option<A11yActionFn>,
    pub on_a11y_text_action: Option<A11yTextActionFn>,
    /// `El::a11y_action`: custom accessibility actions (VoiceOver's Actions rotor, AT-SPI
    /// Action interface, web mirror action buttons), boxed so elements without them pay one
    /// pointer inside `Cold<HandlersRare>`.
    #[allow(
        clippy::box_collection,
        reason = "boxed so an element without custom actions pays one pointer, not a Vec's three"
    )]
    pub custom_a11y_actions: Option<Box<Vec<CustomA11yAction>>>,
    /// `El::on_magic_tap`: iOS VoiceOver two-finger double tap (Magic Tap) handler.
    pub on_magic_tap: Option<MagicTapFn>,
    pub on_paste: Option<PasteFn>,
    pub on_window_focus: Option<WindowFocusFn>,
    /// `El::on_spellcheck`: the app's spell checking setting and what flips it.
    pub on_spellcheck: Option<(bool, WindowFocusFn)>,
    /// `El::on_spellcheck_languages`: keeps the dictionaries a field's menu chose.
    pub on_spellcheck_languages: Option<LanguagesFn>,
    pub modal: Option<ModalSpec>,
    /// `El::on_back_gesture`: predictive back gesture handler (`Started`, `Progressed`, `Cancelled`, `Committed`).
    pub on_back_gesture: Option<BackGestureFn>,
    /// `El::key_layer`: keyboard layer for an open popup while another element keeps focus.
    pub key_layer: Option<InputKeyFn>,
    /// `El::key_layer_up`: key-up counterpart to `El::key_layer`.
    pub key_layer_up: Option<InputKeyFn>,
    /// `El::on_menu_bar_key`: lone-Alt tap, plain `F10`, and `Alt+<char>` mnemonic activator.
    pub menu_bar_key: Option<InputKeyFn>,
    /// `El::on_menu_shortcut`: eager window-wide menu shortcut handler (non-`keys_first`).
    pub menu_shortcut: Option<InputKeyFn>,
    /// `El::on_menu_shortcut_fallback`: fallback window-wide menu shortcut handler (`keys_first`).
    pub menu_shortcut_fallback: Option<InputKeyFn>,
    /// `El::on_press_with`: pointer-only modifier-chord press handlers (`Alt+click`, `Cmd+click`,
    /// etc.), boxed so elements without them pay one pointer inside `Cold<HandlersRare>`.
    #[allow(
        clippy::box_collection,
        reason = "boxed so an element without modified-press handlers pays one pointer, not a Vec's three"
    )]
    pub modified_presses: Option<Box<Vec<ModifiedPress>>>,
    /// `El::on_any_press`: passive window-wide mouse button-down observer.
    pub on_any_press: Option<AnyPressFn>, pub on_press_within: Option<PressFn>, pub keeps_press_from_within: bool, pub on_layout_bounds: Option<crate::el::layout_watch::LayoutBoundsFn>,
    /// `El::modal_secondary_repost` on a non-modal dismiss scrim.
    pub secondary_repost: bool,
    /// `El::pointer_lock`: declarative relative mouse-look capture.
    pub pointer_lock: Option<PointerMotionFn>,
    /// `on_wheel`, `on_magnify` and the other canvas handlers (`canvas_input.rs`).
    pub gestures: Option<Box<crate::input::canvas_input::CanvasInput>>,
    pub on_drag: Option<DragFn>,
    pub drag_out: Option<DragOutFn>,
    pub drag_threshold: Option<f32>,
    /// `El::click_slop`: per-axis mouse/pen click drift slop in points (`None` keeps `CLICK_SLOP`).
    pub click_slop: Option<f32>,
    pub hit_slop: [f32; 4],
    /// `El::touch_drags_at_once`.
    pub touch_at_once: bool,
    /// `El::touch_drag_axis`: `Some(true)` drags horizontally on touch, `Some(false)` vertically.
    pub touch_drag_axis: Option<bool>,
    /// `El::claims_drag_axis`: `Some(true)` claims horizontal drags from descendants, `Some(false)` vertical.
    pub claims_drag_axis: Option<bool>,
    /// `El::claims_drag_axis_ratio`: minimum `|major| / |minor|` ratio for `claims_drag_axis` (`None` = `1.0`).
    pub claims_drag_axis_ratio: Option<f32>,
    /// `El::on_edge_drag`: per-edge registrations (boxed so elements without one pay 8 bytes).
    pub edge_drags: Option<Box<EdgeDrags>>,
    /// `El::on_long_press` / `El::on_long_press_drag` / `El::long_press_delay` / `El::long_press_pointer_kinds` (boxed so elements without one pay 8 bytes).
    pub long_press: Option<Box<LongPressSpec>>,
    /// `El::system_context_menu` (boxed so elements without one pay 8 bytes).
    pub system_context_menu: Option<Box<SystemContextMenuSpec>>,
    /// `El::selection_menu` (boxed so elements without one pay 8 bytes).
    pub selection_menu: Option<Box<SelectionMenuSpec>>,
    /// `El::key_context*` / `El::on_action*` (boxed so elements without keymap data pay 8 bytes).
    pub keymap: Option<Box<crate::el::handlers::keymap::KeymapElSpec>>,
    /// `El::control_click_presses`: on macOS, keep Ctrl + primary click a primary press.
    pub control_click_presses: bool,
    pub on_drag_start: Option<PressFn>,
    pub on_drag_action: Option<DragActionFn>, pub on_drag_end: Option<DragEndFn>,
    pub drop: Option<Box<DropSpec>>,
    pub app_drag: Option<Box<crate::app_drag::AppDragSourceSpec>>,
    pub app_drop: Option<Box<crate::app_drag::AppDropSpec>>,
    pub on_at_bottom: Option<AtBottomFn>,
    pub on_scroll_snap: Option<ScrollSnapFn>,
    pub on_growth_settled: Option<PressFn>,
    /// `El::on_anim_complete`: runs when an animation tagged with `AnimExt::completion(token)` settles or cancels.
    pub on_anim_complete: Option<AnimCompleteFn>,
    /// `El::on_sequence_end`: runs once when a one-shot `El::sequence` finishes.
    pub on_sequence_end: Option<PressFn>,
    /// `on_far_from_bottom` / `on_scroll_tail_gap`: its distance threshold in points, whether it
    /// clamps against the viewport/frame height or stays fixed, and its handler.
    pub on_far_from_bottom: Option<(f32, FarFromBottomBasis, AtBottomFn)>,
    /// `El::on_near_top` / `El::on_near_top_if`: top-distance threshold in points and handler.
    pub on_near_top: Option<(f32, AtBottomFn)>,
    pub on_visible_rows: Option<VisibleRowsFn>,
    pub on_fully_visible_rows: Option<VisibleRowsFn>,
    pub on_visible_rows_detail: Option<VisibleRowsDetailFn>,
    pub on_screen_layout: Option<LayoutTxFn>,
    pub on_drawn_layout: Option<LayoutTxFn>,
    /// `El::on_intersection`: configurable intersection observer (boxed so unused elements pay 8 bytes).
    pub on_intersection: Option<Box<IntersectionObserver>>,
    /// `El::on_mount`: runs once when this element mounts, in the same frame before drawing.
    pub on_mount: Option<PressFn>,
    /// `El::on_unmount`: runs once when this element logically unmounts from the live tree
    /// (removed or entering an exit transition), in the same frame before drawing.
    pub on_unmount: Option<PressFn>,
    /// `El::drawn_rect_into`: where each frame draws the element.
    pub drawn_rect: Option<crate::Live<[f32; 4]>>,
    /// Companion pre-scale local layout width written alongside `drawn_rect`.
    pub drawn_layout_width: Option<crate::Live<f32>>,
    /// `El::reveal_caret_into`: trailing caret rect of the last visible revealed grapheme.
    pub reveal_caret: Option<crate::Live<[f32; 4]>>,
    pub on_scroll_offset: Option<ScrollOffsetFn>,
    pub on_scroll_offset_tx: Option<ScrollOffsetTxFn>, pub on_scroll_end: Option<ScrollOffsetFn>, pub on_scroll_end_tx: Option<ScrollOffsetTxFn>,
    pub selection_copy: Option<SelectionCopy>,
    pub selection_copy_html: Option<SelectionCopy>, pub selection_drag_image: Option<SelectionDragImageFn>,
    pub virtual_document_copy: Option<VirtualDocumentCopy>,
    pub on_selection_change: Option<SelectionChangeFn>,
    /// `El::local_only`: `Some(true)` keeps handlers and edits on this element (and descendants
    /// without an explicit override) local to the active shared window / web island.
    pub local_only: Option<bool>,
    /// Debug builds: where the app set the handlers the commit warnings name.
    #[cfg(debug_assertions)]
    pub sites: HandlerSites,
}

#[cfg(debug_assertions)]
type Site = Option<&'static std::panic::Location<'static>>;

/// Where `on_hover`, `on_hover_change`, `on_pointer_move`, `on_layout`, `on_drawn_layout` and
/// `on_visible_rows` were set.
#[cfg(debug_assertions)]
#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub struct HandlerSites {
    pub hover: Site,
    pub hover_change: Site,
    pub pointer_move: Site,
    pub pointer_lock: Site,
    pub layout: Site,
    pub drawn_layout: Site,
    pub visible_rows: Site,
    pub fully_visible_rows: Site,
    pub visible_rows_detail: Site,
}

/// Per-edge [`El::on_edge_drag`] registrations, indexed by [`SwipeEdge::index`].
#[derive(Clone, Default)]
#[doc(hidden)] pub struct EdgeDrags(pub [Option<(f32, DragFn)>; 4]);

impl EdgeDrags {
    #[doc(hidden)] pub fn set(&mut self, edge: crate::el::SwipeEdge, width: f32, f: DragFn) {
        self.0[edge.index()] = Some((width, f));
    }

    #[doc(hidden)] pub fn get(&self, edge: crate::el::SwipeEdge) -> Option<&(f32, DragFn)> {
        self.0[edge.index()].as_ref()
    }

    #[doc(hidden)] pub fn same(&self, other: &Self) -> bool {
        self.0
            .iter()
            .zip(other.0.iter())
            .all(|(a, b)| match (a, b) {
                (None, None) => true,
                (Some((wa, fa)), Some((wb, fb))) => wa == wb && std::rc::Rc::ptr_eq(fa, fb),
                _ => false,
            })
    }
}

/// First-class long-press configuration and callbacks (`El::on_long_press`,
/// `El::on_long_press_drag`, `El::long_press_delay`, `El::long_press_pointer_kinds`), boxed
/// inside `Cold<HandlersRare>`.
#[derive(Clone)]
#[doc(hidden)] pub struct LongPressSpec {
    pub on_press: Option<PointerFn>,
    pub on_drag: Option<DragFn>,
    /// Positive finite hold duration override in seconds; `None` uses `Runtime::touch_long_press()`.
    pub delay: Option<f64>,
    /// Bitmask of [`crate::PointerKind`] inputs permitted to arm this long-press handler.
    /// Defaults to [`Self::ALL_POINTER_KINDS`] (`Mouse | Touch | Pen`).
    pub pointer_kinds: u8,
}

impl Default for LongPressSpec {
    #[inline]
    fn default() -> Self {
        Self {
            on_press: None,
            on_drag: None,
            delay: None,
            pointer_kinds: Self::ALL_POINTER_KINDS,
        }
    }
}

/// Opt-in native system context menu configuration (`El::system_context_menu`), boxed inside
/// `Cold<HandlersRare>` so elements without one pay one pointer.
#[derive(Clone)]
#[doc(hidden)] pub struct SystemContextMenuSpec {
    pub build: SystemContextMenuBuildFn,
    pub on_action: SystemContextMenuActionFn,
}

impl SystemContextMenuSpec {
    #[doc(hidden)] pub fn same(&self, other: &Self) -> bool {
        std::rc::Rc::ptr_eq(&self.build, &other.build)
            && std::rc::Rc::ptr_eq(&self.on_action, &other.on_action)
    }
}

/// Selectable-text context menu customization (`El::selection_menu`), boxed inside
/// `Cold<HandlersRare>` so elements without one pay one pointer.
#[derive(Clone)]
#[doc(hidden)] pub struct SelectionMenuSpec {
    pub build: SelectionMenuBuildFn,
    pub on_pick: SelectionMenuPickFn,
}

impl SelectionMenuSpec {
    #[doc(hidden)] pub fn same(&self, other: &Self) -> bool {
        std::rc::Rc::ptr_eq(&self.build, &other.build)
            && std::rc::Rc::ptr_eq(&self.on_pick, &other.on_pick)
    }
}

impl LongPressSpec {
    #[doc(hidden)] pub const KIND_MOUSE: u8 = 1 << 0;
    pub const KIND_TOUCH: u8 = 1 << 1;
    #[doc(hidden)] pub const KIND_PEN: u8 = 1 << 2;
    pub const ALL_POINTER_KINDS: u8 =
        Self::KIND_MOUSE | Self::KIND_TOUCH | Self::KIND_PEN;

    #[inline]
    #[doc(hidden)] pub const fn pointer_kind_bit(kind: crate::PointerKind) -> u8 {
        match kind {
            crate::PointerKind::Mouse => Self::KIND_MOUSE,
            crate::PointerKind::Touch => Self::KIND_TOUCH,
            crate::PointerKind::Pen => Self::KIND_PEN,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn pointer_kinds_mask(
        kinds: impl IntoIterator<Item = crate::PointerKind>,
    ) -> u8 {
        kinds
            .into_iter()
            .fold(0u8, |mask, kind| mask | Self::pointer_kind_bit(kind))
    }

    #[inline]
    #[doc(hidden)] pub const fn allows_pointer_kind(&self, kind: crate::PointerKind) -> bool {
        (self.pointer_kinds & Self::pointer_kind_bit(kind)) != 0
    }

    #[inline]
    #[doc(hidden)] pub fn has_handler(&self) -> bool {
        self.on_press.is_some() || self.on_drag.is_some()
    }

    #[inline]
    #[doc(hidden)] pub fn is_default_empty(&self) -> bool {
        !self.has_handler()
            && self.delay.is_none()
            && self.pointer_kinds == Self::ALL_POINTER_KINDS
    }

    #[doc(hidden)] pub fn same(&self, other: &Self) -> bool {
        let same_press = match (&self.on_press, &other.on_press) {
            (None, None) => true,
            (Some(a), Some(b)) => std::rc::Rc::ptr_eq(a, b),
            _ => false,
        };
        let same_drag = match (&self.on_drag, &other.on_drag) {
            (None, None) => true,
            (Some(a), Some(b)) => std::rc::Rc::ptr_eq(a, b),
            _ => false,
        };
        same_press
            && same_drag
            && self.delay.map(f64::to_bits) == other.delay.map(f64::to_bits)
            && self.pointer_kinds == other.pointer_kinds
    }

    #[doc(hidden)] pub fn same_shape(&self, other: &Self) -> bool {
        self.on_press.is_some() == other.on_press.is_some()
            && self.on_drag.is_some() == other.on_drag.is_some()
            && self.delay.map(f64::to_bits) == other.delay.map(f64::to_bits)
            && self.pointer_kinds == other.pointer_kinds
    }
}

impl Handlers {
    /// Borrows [`HandlersRare`] when both mid and rare tiers are allocated (zero allocation).
    #[inline(always)]
    #[doc(hidden)] pub fn rare_get(&self) -> Option<&HandlersRare> {
        self.mid.get().and_then(|m| m.rare.get())
    }

    /// Mutably borrows [`HandlersRare`] only when both mid and rare tiers are already allocated,
    /// avoiding allocating `HandlersMid` on clear/reset paths.
    #[inline(always)]
    #[doc(hidden)] pub fn rare_mut_if_some(&mut self) -> Option<&mut HandlersRare> {
        self.mid.get_mut_if_some().and_then(|m| m.rare.get_mut_if_some())
    }

    #[inline]
    #[doc(hidden)] pub fn has_long_press(&self) -> bool {
        self.rare_get().is_some_and(|r| {
            r.long_press
                .as_deref()
                .is_some_and(LongPressSpec::has_handler)
        })
    }

    #[inline]
    #[doc(hidden)] pub fn has_modified_press(&self) -> bool {
        self.rare_get()
            .is_some_and(|r| r.modified_presses.as_deref().is_some_and(|m| !m.is_empty()))
    }

    /// Returns the matching [`crate::El::on_press_with`] handler for `held_mods` on `platform`
    /// (ignoring empty modifier chords; last matching registration wins).
    #[doc(hidden)] pub fn matching_modified_press(
        &self,
        held_mods: crate::Mods,
        platform: crate::KeyPlatform,
    ) -> Option<PressFn> {
        let got = crate::edit::held(held_mods, platform);
        if got == 0 {
            return None;
        }
        let list = self.rare_get()?.modified_presses.as_deref()?;
        list.iter()
            .rev()
            .find(|entry| {
                let want = mod_chord_bits(entry.mods, platform);
                want != 0 && want == got
            })
            .map(|entry| entry.handler.clone())
    }

    /// Active `El::press_scale` / `El::press_scale_xy` factors, or `None` when at the `[1.0, 1.0]` sentinel.
    #[inline]
    #[doc(hidden)] pub fn press_scale_opt(&self) -> Option<[f32; 2]> {
        (self.press_scale != [1.0, 1.0]).then_some(self.press_scale)
    }

    /// True when `El::press_scale` or `El::press_scale_xy` is set.
    #[inline]
    #[doc(hidden)] pub fn has_press_scale(&self) -> bool {
        self.press_scale != [1.0, 1.0]
    }

    #[inline]
    #[doc(hidden)] pub fn has_primary(&self) -> bool {
        self.on_press.is_some()
            || self.on_hover.is_some()
            || self.mid.get().is_some_and(|m| {
                m.on_double_press.is_some()
                    || m.rare.get().is_some_and(|r| {
                        r.on_drag.is_some()
                            || r.drag_out.is_some()
                            || r.app_drag.is_some()
                            || r.pointer_lock.is_some()
                            || r.long_press
                                .as_deref()
                                .is_some_and(LongPressSpec::has_handler)
                    })
            })
    }

    #[inline]
    #[doc(hidden)] pub fn takes_hit(&self) -> bool {
        self.on_press.is_some()
            || self.on_secondary_press.is_some()
            || self.on_hover.is_some()
            || self.on_hover_change.is_some()
            || self.mid.get().is_some_and(|m| {
                m.on_pointer_move.is_some()
                    || m.on_double_press.is_some()
                    || m.on_middle_press.is_some()
                    || m.rare.get().is_some_and(|r| {
                        r.pointer_lock.is_some()
                            || r.modified_presses.as_deref().is_some_and(|m| !m.is_empty())
                            || r.on_drag.is_some()
                            || r.drag_out.is_some()
                            || r.app_drag.is_some()
                            || r.long_press
                                .as_deref()
                                .is_some_and(LongPressSpec::has_handler)
                            || r.system_context_menu.is_some()
                            || r.modal.is_some()
                            || r.control_click_presses || r.on_press_within.is_some() || r.keeps_press_from_within
                            || r.gestures.as_ref().is_some_and(|g| g.takes_gestures())
                    })
            })
    }

    /// Resets every field back to [`Handlers::EMPTY`], dropping closures and `Cold<HandlersMid>`
    /// in place (strictly outside any TLS pool borrow).
    #[inline]
    #[doc(hidden)] pub fn reset_to_empty(&mut self) {
        let Self {
            mid,
            on_press,
            on_secondary_press,
            on_hover,
            on_hover_change,
            press_scale,
            press_offset,
            cursor,
            no_disabled_cursor,
            press_on_down,
        } = self;
        *mid = Cold::NONE;
        *on_press = None;
        *on_secondary_press = None;
        *on_hover = None;
        *on_hover_change = None;
        *press_scale = [1.0, 1.0];
        *press_offset = None;
        *cursor = None;
        *no_disabled_cursor = false;
        *press_on_down = false;
    }
}

impl Empty for Handlers {
    const EMPTY: &'static Self = &Handlers {
        mid: Cold::NONE,
        on_press: None,
        on_secondary_press: None,
        on_hover: None,
        on_hover_change: None,
        press_scale: [1.0, 1.0],
        press_offset: None,
        cursor: None,
        no_disabled_cursor: false,
        press_on_down: false,
    };

    const RECYCLES: bool = true;

    fn alloc_cold_rc() -> std::rc::Rc<Self> {
        crate::el::pool::alloc_handlers_rc()
    }

    fn recycle_cold_rc(rc: std::rc::Rc<Self>) {
        crate::el::pool::recycle_handlers_rc(rc);
    }

    #[inline(never)]
    fn drop_cold_rc(rc: Rc<Self>) {
        if Rc::strong_count(&rc) == 1 && Rc::weak_count(&rc) == 0 {
            Self::recycle_cold_rc(rc);
        }
    }

    #[cold]
    #[inline(never)]
    fn make_mut_slow(rc: &mut Rc<Self>) -> &mut Self { Rc::make_mut(rc) }
}

/// Recycled `Rc<HandlersMid>` cap (`<= 200 B` each, `<= 200 KiB` on 64-bit; drained on `rest()`).
const MAX_HANDLERS_MID_POOL_LEN: usize = 1_024;
/// Recycled `Rc<HandlersRare>` cap (trimmed to `COLD_POOL_TRIM_KEEP`; drained on `rest()`).
const MAX_HANDLERS_RARE_POOL_LEN: usize = 256;

rune_core::tls::thread_local! {
    static HANDLERS_MID_POOL: RefCell<ColdRcPool<HandlersMid>> = const { RefCell::new(ColdRcPool::new(&COLD_POOL_GAUGE)) };
    static HANDLERS_RARE_POOL: RefCell<ColdRcPool<HandlersRare>> = const { RefCell::new(ColdRcPool::new(&COLD_POOL_GAUGE)) };
}

fn clear_handlers_mid_pool() { clear_cold_rc_pool(&HANDLERS_MID_POOL); }
fn trim_handlers_mid_pool() { trim_cold_rc_pool(&HANDLERS_MID_POOL); }
fn clear_handlers_rare_pool() { clear_cold_rc_pool(&HANDLERS_RARE_POOL); }
fn trim_handlers_rare_pool() { trim_cold_rc_pool(&HANDLERS_RARE_POOL); }

fn recycle_handler_tier<T: Empty>(mut rc: Rc<T>, pool: &'static rune_core::tls::LocalKey<RefCell<ColdRcPool<T>>>, max: usize, clear: fn(), trim: fn()) {
    let Some(slot) = Rc::get_mut(&mut rc) else { return };
    // Reset strictly outside any TLS borrow so nested `Drop`s (and cascading tiers) never re-enter.
    *slot = T::EMPTY.clone();
    park_cold_rc(pool, rc, max, clear, trim);
}

impl Empty for HandlersMid {
    const EMPTY: &'static Self = &HandlersMid {
        rare: Cold::NONE,
        on_double_press: None,
        on_middle_press: None,
        on_focus_change: None,
        on_focus_within_change: None,
        on_pressing_change: None,
        on_pointer_move: None,
        on_escape: None,
        on_layout: None,
        on_visible: None,
        hover_delay: [0.0; 2],
        hover_tracks_bounds: false,
        wheel_passes_below: false,
        on_layout_exact: false,
    };

    const RECYCLES: bool = true;
    fn alloc_cold_rc() -> Rc<Self> { pop_cold_rc(&HANDLERS_MID_POOL).unwrap_or_else(|| Rc::new(Self::EMPTY.clone())) }
    fn recycle_cold_rc(rc: Rc<Self>) { recycle_handler_tier(rc, &HANDLERS_MID_POOL, MAX_HANDLERS_MID_POOL_LEN, clear_handlers_mid_pool, trim_handlers_mid_pool); }
    #[inline(never)]
    fn drop_cold_rc(rc: Rc<Self>) { if Rc::strong_count(&rc) == 1 && Rc::weak_count(&rc) == 0 { Self::recycle_cold_rc(rc); } }
    #[cold]
    #[inline(never)]
    fn make_mut_slow(rc: &mut Rc<Self>) -> &mut Self { Rc::make_mut(rc) }
}

impl Empty for HandlersRare {
    const EMPTY: &'static Self = &HandlersRare {
        on_a11y_action: None,
        on_a11y_text_action: None,
        custom_a11y_actions: None,
        on_magic_tap: None,
        on_paste: None,
        on_window_focus: None,
        on_spellcheck: None,
        on_spellcheck_languages: None,
        modal: None,
        on_back_gesture: None,
        key_layer: None,
        key_layer_up: None,
        menu_bar_key: None,
        menu_shortcut: None,
        menu_shortcut_fallback: None,
        modified_presses: None,
        on_any_press: None, on_press_within: None, keeps_press_from_within: false, on_layout_bounds: None,
        secondary_repost: false,
        pointer_lock: None,
        gestures: None,
        on_drag: None,
        drag_out: None,
        drag_threshold: None,
        click_slop: None,
        hit_slop: [0.0; 4],
        touch_at_once: false,
        touch_drag_axis: None,
        claims_drag_axis: None, claims_drag_axis_ratio: None,
        edge_drags: None,
        long_press: None,
        system_context_menu: None,
        selection_menu: None,
        keymap: None,
        control_click_presses: false,
        on_drag_start: None,
        on_drag_action: None, on_drag_end: None,
        drop: None,
        app_drag: None,
        app_drop: None,
        on_at_bottom: None,
        on_scroll_snap: None,
        on_growth_settled: None,
        on_anim_complete: None, on_sequence_end: None,
        on_far_from_bottom: None,
        on_near_top: None,
        on_visible_rows: None,
        on_fully_visible_rows: None,
        on_visible_rows_detail: None,
        on_screen_layout: None,
        on_drawn_layout: None,
        on_intersection: None,
        on_mount: None,
        on_unmount: None,
        drawn_rect: None,
        drawn_layout_width: None,
        reveal_caret: None,
        on_scroll_offset: None,
        on_scroll_offset_tx: None, on_scroll_end: None, on_scroll_end_tx: None,
        selection_copy: None,
        selection_copy_html: None, selection_drag_image: None,
        virtual_document_copy: None,
        on_selection_change: None,
        local_only: None,
        #[cfg(debug_assertions)]
        sites: HandlerSites {
            hover: None,
            hover_change: None,
            pointer_move: None,
            pointer_lock: None,
            layout: None,
            drawn_layout: None,
            visible_rows: None,
            fully_visible_rows: None,
            visible_rows_detail: None,
        },
    };

    const RECYCLES: bool = true;
    fn alloc_cold_rc() -> Rc<Self> { pop_cold_rc(&HANDLERS_RARE_POOL).unwrap_or_else(|| Rc::new(Self::EMPTY.clone())) }
    fn recycle_cold_rc(rc: Rc<Self>) { recycle_handler_tier(rc, &HANDLERS_RARE_POOL, MAX_HANDLERS_RARE_POOL_LEN, clear_handlers_rare_pool, trim_handlers_rare_pool); }
    #[cold] #[inline(never)]
    fn drop_cold_rc(rc: Rc<Self>) { if Rc::strong_count(&rc) == 1 && Rc::weak_count(&rc) == 0 { Self::recycle_cold_rc(rc); } }
    #[cold] #[inline(never)]
    fn make_mut_slow(rc: &mut Rc<Self>) -> &mut Self { Rc::make_mut(rc) }
}

#[cfg(test)]
mod pool_tests {
    use std::cell::Cell;

    use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};

    use super::*;
    use crate::el::visuals::slot::{COLD_POOL_TRIM_KEEP, cold_rc_pool_stats};

    struct DropCount(Rc<Cell<usize>>);

    impl Drop for DropCount {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    #[test]
    fn handlers_mid_and_rare_recycle_pointers_reset_fields_and_cascade() {
        run_thread_rest_hooks();
        clear_handlers_mid_pool();
        clear_handlers_rare_pool();

        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::size_of::<crate::El>(), 160);
            assert!(std::mem::size_of::<Handlers>() <= 128);
            assert!(std::mem::size_of::<HandlersMid>() <= 176);
        }

        let drops = Rc::new(Cell::new(0usize));
        let mid_probe = DropCount(Rc::clone(&drops));
        let rare_probe = DropCount(Rc::clone(&drops));

        let (mid_addr, rare_addr) = {
            let mut h: Cold<Handlers> = Cold::NONE;
            h.on_double_press = Some(Rc::new(move |_, _| {
                let _ = &mid_probe;
            }));
            h.hover_delay = [0.2, 0.3];
            h.wheel_passes_below = true;
            h.on_layout_exact = true;
            h.on_drawn_layout = Some(Rc::new(move |_, _, _| {
                let _ = &rare_probe;
            }));
            h.secondary_repost = true;
            h.drag_threshold = Some(8.0);
            let h_ref = h.get().expect("handlers allocated");
            let ma = std::ptr::from_ref(h_ref.mid.get().expect("mid allocated")).addr();
            let ra = std::ptr::from_ref(h_ref.rare_get().expect("rare allocated")).addr();
            (ma, ra)
        };

        assert_eq!(drops.get(), 2, "recycled mid/rare tiers must drop prior closures immediately");

        for pool in [
            cold_rc_pool_stats(&HANDLERS_MID_POOL),
            cold_rc_pool_stats(&HANDLERS_RARE_POOL),
        ] {
            let (len, retained, lease) = pool;
            assert_eq!(len, 1);
            assert!(retained > 0);
            if procwatch::gauges_enabled() {
                assert_eq!(lease, retained);
            }
        }

        let mut reused: Cold<Handlers> = Cold::NONE;
        reused.wheel_passes_below = true;
        {
            let mid = reused.get().unwrap().mid.get().unwrap();
            assert_eq!(std::ptr::from_ref(mid).addr(), mid_addr);
            assert!(mid.on_double_press.is_none());
            assert_eq!(mid.hover_delay, [0.0; 2]);
            assert!(!mid.on_layout_exact);
            assert!(mid.rare.is_empty());
        }

        reused.secondary_repost = true;
        {
            let rare = reused.get().unwrap().rare_get().unwrap();
            assert_eq!(std::ptr::from_ref(rare).addr(), rare_addr);
            assert!(rare.on_drawn_layout.is_none());
            assert_eq!(rare.drag_threshold, None);
        }

        drop(reused);
        run_thread_rest_hooks();
        assert_eq!(cold_rc_pool_stats(&HANDLERS_MID_POOL), (0, 0, 0));
        assert_eq!(cold_rc_pool_stats(&HANDLERS_RARE_POOL), (0, 0, 0));
    }

    #[test]
    fn handlers_mid_and_rare_skip_shared_enforce_cap_and_drain_on_hooks() {
        clear_handlers_mid_pool();
        clear_handlers_rare_pool();

        let mut shared_mid: Cold<HandlersMid> = Cold::NONE;
        shared_mid.wheel_passes_below = true;
        let clone_mid = shared_mid.clone();
        drop(shared_mid);
        assert_eq!(cold_rc_pool_stats(&HANDLERS_MID_POOL).0, 0);
        assert!(clone_mid.wheel_passes_below);
        drop(clone_mid);
        assert_eq!(cold_rc_pool_stats(&HANDLERS_MID_POOL).0, 1);

        let mut shared_rare: Cold<HandlersRare> = Cold::NONE;
        shared_rare.secondary_repost = true;
        let clone_rare = shared_rare.clone();
        drop(shared_rare);
        assert_eq!(cold_rc_pool_stats(&HANDLERS_RARE_POOL).0, 0);
        assert!(clone_rare.secondary_repost);
        drop(clone_rare);
        assert_eq!(cold_rc_pool_stats(&HANDLERS_RARE_POOL).0, 1);

        clear_handlers_mid_pool();
        clear_handlers_rare_pool();

        let mut mid_burst: Vec<Cold<HandlersMid>> =
            Vec::with_capacity(MAX_HANDLERS_MID_POOL_LEN + 8);
        for _ in 0..(MAX_HANDLERS_MID_POOL_LEN + 8) {
            let mut m: Cold<HandlersMid> = Cold::NONE;
            m.wheel_passes_below = true;
            mid_burst.push(m);
        }
        drop(mid_burst);

        let mut rare_burst: Vec<Cold<HandlersRare>> =
            Vec::with_capacity(MAX_HANDLERS_RARE_POOL_LEN + 8);
        for _ in 0..(MAX_HANDLERS_RARE_POOL_LEN + 8) {
            let mut r: Cold<HandlersRare> = Cold::NONE;
            r.secondary_repost = true;
            rare_burst.push(r);
        }
        drop(rare_burst);

        let (ml, mr, mlease) = cold_rc_pool_stats(&HANDLERS_MID_POOL);
        assert_eq!(ml, MAX_HANDLERS_MID_POOL_LEN);
        #[cfg(target_pointer_width = "64")]
        assert!(mr <= 256 * 1024);
        if procwatch::gauges_enabled() {
            assert_eq!(mlease, mr);
        }

        let (rl, rr, rlease) = cold_rc_pool_stats(&HANDLERS_RARE_POOL);
        assert_eq!(rl, MAX_HANDLERS_RARE_POOL_LEN);
        assert!(rr > 0);
        if procwatch::gauges_enabled() {
            assert_eq!(rlease, rr);
        }

        run_thread_trim_hooks();
        let (ml, mr, mlease) = cold_rc_pool_stats(&HANDLERS_MID_POOL);
        assert_eq!(ml, COLD_POOL_TRIM_KEEP);
        if procwatch::gauges_enabled() {
            assert_eq!(mlease, mr);
        }
        let (rl, rr, rlease) = cold_rc_pool_stats(&HANDLERS_RARE_POOL);
        assert_eq!(rl, COLD_POOL_TRIM_KEEP);
        if procwatch::gauges_enabled() {
            assert_eq!(rlease, rr);
        }

        run_thread_rest_hooks();
        assert_eq!(cold_rc_pool_stats(&HANDLERS_MID_POOL), (0, 0, 0));
        assert_eq!(cold_rc_pool_stats(&HANDLERS_RARE_POOL), (0, 0, 0));
    }
}
