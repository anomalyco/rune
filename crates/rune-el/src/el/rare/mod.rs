//! What keeps `El` at three cache lines: rarely set fields behind `Cold<ElCold>`, booleans packed
//! into `ElFlags`, and the role as a one-byte `RoleTag`. A plain row, column, box or text
//! allocates none of them.

use std::cell::RefCell;
use std::rc::Rc;

use rune_motion::{Anim, Blend, Curve, Effect, Reveal, Spring, SpringPair, Transition, Vec2, Velocity};

use crate::cold::{Cold, Empty};
use crate::el::visuals::slot::{
    COLD_POOL_GAUGE, ColdRcPool, clear_cold_rc_pool, park_cold_rc, pop_cold_rc, trim_cold_rc_pool,
};
use crate::el::{A11y, Anchor, FocusSpec, GrowthSpec, ImePurpose, InputSpec, OptionAsAlt, ScrollAxes, ScrollEdges, ScrollSpec, Sticky, WindowDrag};

mod flags;
mod native_view;
#[doc(hidden)] pub use flags::{ElFlags, RoleTag, VirtualFlat};
pub use native_view::AsHostedNativeView;
#[doc(hidden)] pub use native_view::{HostedNativeView, HostedNativeViewSlot};

/// Common element cold fields kept inline (`<= 160 B` on 64-bit, matching `NodeCold`) so elements
/// that only set `label`, `help`, `a11y`, `focus`, `input`, `scroll`, `trace_name`,
/// `trace_namespace`, or `memo` avoid allocating the ~750 B [`ElRare`] tail. Rare fields
/// auto-deref through `rare`.
#[derive(Clone)]
#[doc(hidden)] pub struct ElCold {
    pub rare: Cold<ElRare>,
    #[doc(hidden)] pub focus: Cold<FocusSpec>,
    /// Memo attachment preserved when `cold_mut()` materializes `ElCold` on a memo placeholder.
    #[doc(hidden)] pub memo: Option<crate::memo::BuiltRc>,
    pub input: Option<Box<InputSpec>>,
    /// `El::level` and `El::expanded`.
    #[doc(hidden)] pub a11y: A11y,
    pub label: Option<std::borrow::Cow<'static, str>>,
    #[doc(hidden)] pub help: Option<Box<str>>,
    pub trace_name: Option<&'static str>,
    #[doc(hidden)] pub trace_namespace: Option<(&'static str, &'static str)>,
    pub time_scale: f32,
    #[doc(hidden)] pub scroll: Option<ScrollSpec>,
    pub scroll_axes: ScrollAxes,
    /// `El::help_when_truncated`: the tooltip shows only while the text is cut short.
    #[doc(hidden)] pub help_cut: bool,
    /// `El::help_open`: the tooltip shows whatever the pointer does.
    #[doc(hidden)] pub help_open: bool,
    /// `El::help_side`: the side the tooltip shows on; None for under the element.
    #[doc(hidden)] pub help_side: Option<crate::Side>,
    /// `El::selection_enabled`: `Some(false)` turns off selectable texts in this subtree,
    /// `Some(true)` turns them back on under an ancestor's `false`; `None` inherits.
    #[doc(hidden)] pub selection_enabled: Option<bool>,
    /// `El::trailing_space_on_double_click`: `Some(false)` keeps a double-click's word without
    /// trailing spaces or tabs on Windows, `Some(true)` restores the platform rule; `None` inherits.
    #[doc(hidden)] pub trailing_space_on_double_click: Option<bool>,
    /// `El::freeze_while_selected`: `Some(true)` pins selectable read-only text in this subtree
    /// to a snapshot while armed, dragging, or holding a non-empty selection; `None` inherits.
    #[doc(hidden)] pub freeze_while_selected: Option<bool>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<ElCold>() <= 160);

impl std::ops::Deref for ElCold {
    type Target = ElRare;
    #[inline(always)]
    fn deref(&self) -> &ElRare {
        &self.rare
    }
}

impl std::ops::DerefMut for ElCold {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut ElRare {
        &mut self.rare
    }
}

/// How a descendant follows the bottom of a growth row. Store the translation
/// clamp as bits so memo and paint comparisons preserve exact float identity.
#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub enum RowBottom {
    Move { min_top_bits: u32 },
    Stretch,
}

/// Rarely set element fields (overlays, portals, virtualization, live bindings, scroll/help
/// extras, native views, materials, custom data, and debug locations) allocated behind
/// `ElCold::rare` only when populated.
#[derive(Clone)]
#[doc(hidden)] pub struct ElRare {
    pub looping: Option<Box<rune_motion::LoopSpec>>,
    #[doc(hidden)] pub loop_times: Option<u32>,
    pub transition: Option<Box<Transition>>,
    #[doc(hidden)] pub motion: Option<Spring>,
    pub ride_bottom: Option<RowBottom>,
    /// A role outside `RoleTag`'s table, read when the tag is `RoleTag::CUSTOM`.
    #[doc(hidden)] pub role: &'static str,
    pub live: Vec<crate::live::Bound>,
    #[doc(hidden)] pub above: Option<Anchor>,
    pub above_boundary: Option<String>,
    #[doc(hidden)] pub portal: Option<Box<crate::el::ElPortalCold>>,
    pub span_y_of: Option<Rc<str>>,
    #[doc(hidden)] pub frame_motion: Option<Box<Anim>>,
    pub opacity_motion: Option<Box<Anim>>,
    #[doc(hidden)] pub lead: Option<(Spring, Spring)>,
    /// `El::animated_changes`: an ancestor's `El::instant_changes` stops here.
    #[doc(hidden)] pub animated_changes: bool,
    /// `El::unmirrored`: a right-to-left parent doesn't mirror where it sits.
    #[doc(hidden)] pub unmirrored: bool,
    /// `El::lang`: `None` = inherit, `Some(None)` = explicit clear (`""`), `Some(Some(lang))` = canonical tag.
    #[doc(hidden)] pub lang: Option<Option<crate::text::Language>>,
    /// `El::width_leads`: the X axis springs faster when resizing or traveling.
    #[doc(hidden)] pub width_leads: bool,
    /// `El::instant_entrances`: what this subtree gains mounts whole.
    #[doc(hidden)] pub instant_entrances: bool,
    /// `El::mount_whole`: mount this subtree whole on its mounting commit only.
    #[doc(hidden)] pub mount_whole: bool,
    /// `El::modal_exempt`: keep this subtree live outside active modal isolation.
    #[doc(hidden)] pub modal_exempt: bool,
    /// `El::ime_option_as_alt` / `El::ime_option_as_alt_mode`.
    #[doc(hidden)] pub option_as_alt: OptionAsAlt,
    /// `El::ime_purpose`.
    #[doc(hidden)] pub ime_purpose: ImePurpose,
    /// `El::window_drag_only` / `El::window_drag_thresholded` / `El::window_resize` mode, read when `ElFlags` holds the cold drag tag.
    #[doc(hidden)] pub window_drag_cold: WindowDrag,
    pub transition_motion: Option<Box<(Anim, Anim)>>,
    #[doc(hidden)] pub transition_opacity_motion: Option<Box<(Anim, Anim)>>,
    /// `El::enter_in_instant`: play this element's entrance transition in a `Tx::instant` commit.
    #[doc(hidden)] pub enter_in_instant: bool,
    pub matched: Option<Rc<str>>,
    #[doc(hidden)] pub matched_motion: Option<Box<Anim>>,
    /// `El::wheel_scrolls`: the viewport a wheel over this element scrolls.
    #[doc(hidden)] pub wheel_scrolls: Option<Box<str>>,
    /// `El::stick_bottom_stop_at`: `(target_key, top_offset)` guard for `stick_bottom`.
    #[doc(hidden)] pub stick_bottom_stop: Option<(Rc<str>, f32)>,
    /// Cold CSS Scroll Snap viewport and/or child configuration (`El::scroll_snap_*`, `scroll_padding*`).
    #[doc(hidden)] pub scroll_snap: Option<Box<crate::el::ScrollSnapSpec>>,
    /// `El::bind_path`: runs during flattening once this element's full tree path is known.
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub on_path: Option<Rc<dyn Fn(&str, &mut crate::el::PathBind)>>,
    pub sticky: Option<Box<Sticky>>,
    #[doc(hidden)] pub scroll_edges: ScrollEdges,
    pub growth: Option<Box<GrowthSpec>>,
    #[doc(hidden)] pub virtual_estimate: Option<f32>,
    /// Axis of a virtual list (`None` for `.virtualize(..)`, which auto-detects from layout/scroll).
    #[doc(hidden)] pub virtual_axis: Option<crate::el::virtual_list::VirtualAxis>,
    /// 2D wrapped virtual grid configuration (`El::virtual_grid` / `El::virtual_grid_cols`).
    #[doc(hidden)] pub virtual_grid: Option<crate::el::virtual_list::VirtualGridSpec>,
    /// Sorted, deduplicated full-width row entries (`El::virtual_grid_full_rows` /
    /// `El::virtual_grid_sections`).
    #[doc(hidden)] pub virtual_grid_full_rows: Option<Rc<[crate::el::virtual_list::GridFullRow]>>,
    /// Rows `El::virtual_rows` builds at layout time, in place of `children`.
    #[doc(hidden)] pub virtual_rows: Option<Rc<crate::el::virtual_rows::RowSource>>,
    /// [`El::virtual_rows_version`](crate::El::virtual_rows_version), hashed.
    #[doc(hidden)] pub virtual_rows_version: Option<u64>,
    /// [`El::virtual_rows_prefix_version`](crate::El::virtual_rows_prefix_version), hashed.
    #[doc(hidden)] pub virtual_rows_prefix_version: Option<u64>,
    /// [`El::virtual_rows_append_only`](crate::El::virtual_rows_append_only).
    #[doc(hidden)] pub virtual_rows_append_only: bool,
    /// [`El::virtual_selection_skip_eager`](crate::El::virtual_selection_skip_eager).
    #[doc(hidden)] pub virtual_selection_skip_eager: bool,
    /// [`El::virtual_overscan`](crate::El::virtual_overscan), clamped `(overscan, edge)` in viewports.
    #[doc(hidden)] pub virtual_overscan: Option<(f32, f32)>,
    /// [`El::virtual_keep_mounted_up_to`](crate::El::virtual_keep_mounted_up_to); `0` disables.
    #[doc(hidden)] pub virtual_keep_mounted_up_to: u32,
    /// [`El::virtual_fill`](crate::El::virtual_fill), offscreen overscan fill policy.
    #[doc(hidden)] pub virtual_fill: crate::el::VirtualFill,
    /// [`El::virtual_row_heights`](crate::El::virtual_row_heights).
    #[doc(hidden)] pub virtual_row_heights: Option<crate::el::virtual_rows::RowHeights>,
    /// [`El::virtual_row_heights_version`](crate::El::virtual_row_heights_version), hashed.
    #[doc(hidden)] pub virtual_row_heights_version: Option<u64>,
    /// [`El::virtual_row_estimates`](crate::El::virtual_row_estimates).
    #[doc(hidden)] pub virtual_row_estimates: Option<crate::el::virtual_rows::RowHeights>,
    /// [`El::virtual_row_estimates_version`](crate::El::virtual_row_estimates_version), hashed.
    #[doc(hidden)] pub virtual_row_estimates_version: Option<u64>,
    /// [`El::virtual_row_set_pos`](crate::El::virtual_row_set_pos).
    #[doc(hidden)] pub virtual_row_set_pos: Option<crate::el::virtual_rows::RowSetPos>,
    /// [`El::virtual_row_labels`](crate::El::virtual_row_labels).
    #[doc(hidden)] pub virtual_row_labels: Option<crate::el::virtual_rows::RowLabels>,
    /// [`El::virtual_sticky_headers`](crate::El::virtual_sticky_headers) / [`El::virtual_sticky_header_levels`](crate::El::virtual_sticky_header_levels), sorted and row-deduplicated `(row_index, depth)` entries.
    #[doc(hidden)] pub virtual_sticky_headers: Option<Rc<[(usize, u8)]>>,
    /// [`El::visible_rows_inset`](crate::El::visible_rows_inset), clamped `(start, end)` occlusion inset in points.
    #[doc(hidden)] pub virtual_visible_inset: Option<(f32, f32)>,
    /// [`El::virtual_items`](crate::El::virtual_items): app-windowed keyed item source.
    #[doc(hidden)] pub virtual_items: Option<Rc<dyn crate::el::items::VirtualItems>>,
    /// [`El::retained`](crate::El::retained): opt-in keyed retained reactive boundary.
    #[doc(hidden)] pub retained: Option<Rc<crate::memo::retained::RetainedSpec>>,
    /// [`El::retained_layer`](crate::El::retained_layer): opt-in independently presented 2D layer.
    #[doc(hidden)] pub retained_layer: Option<Box<crate::present::RetainedLayerSpec>>,
    /// The memo this element was expanded from (`El::expand_memo`) to mount virtual rows.
    #[doc(hidden)] pub expanded_memo: Option<crate::memo::BuiltRc>,
    /// Preserved public `memo` / `region` `(path, version)` identity when `El::expand_memo` runs.
    #[doc(hidden)] pub memo_identity: Option<(Rc<str>, u64)>,
    /// Per-list flattened-slice reuse tag for a `virtual_rows` list inside a kept `region`.
    #[doc(hidden)] pub virtual_flat: VirtualFlat,
    pub glide: Option<crate::growth::FoldGlide>,
    /// Per-keycap icons for `El::help_keys`, indexed by keycap order across rows.
    #[doc(hidden)] pub help_icons: Vec<(u32, crate::el::HelpKeyIcon)>,
    /// Relative descendant key path whose visible text node gates `help_cut` (`None` = self).
    #[doc(hidden)] pub help_cut_target: Option<String>,
    /// Byte offset inside `help` of trailing rows kept visible when untruncated (`0` = none).
    #[doc(hidden)] pub help_cut_rest: usize,
    /// `El::help_delay`: seconds before the tooltip shows; None for default.
    #[doc(hidden)] pub help_delay: Option<f64>,
    /// `El::help_anchor`: key or key path of the element the tooltip places against.
    #[doc(hidden)] pub help_anchor: Option<String>,
    /// `El::large_content`: iOS Large Content Viewer title and optional icon.
    #[doc(hidden)] pub large_content: Option<Box<crate::el::LargeContentSpec>>,
    pub material: Option<(crate::SystemMaterial, crate::MaterialParams)>,
    #[doc(hidden)] pub native_view: Option<HostedNativeView>,
    /// `El::aspect_fit`'s width over height; 0 when unset.
    #[doc(hidden)] pub aspect_fit: f32,
    /// Outside disc: logical ascent, descent and line height; resolved with this commit's scale.
    #[doc(hidden)] pub list_disc: Option<[f32; 3]>,
    /// `El::data`: one value per type.
    #[doc(hidden)] pub data: Vec<crate::el::data::ElData>,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub scroll_source: Option<&'static std::panic::Location<'static>>,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub virtual_source: Option<&'static std::panic::Location<'static>>,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub virtual_append_source: Option<&'static std::panic::Location<'static>>,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub virtual_items_source: Option<&'static std::panic::Location<'static>>,
}

/// Maximum recycled `Rc<ElCold>` allocations retained in TLS (`<= 160 B` payload + `16 B` `Rc`
/// header + `8 B` `Vec` slot = `<= 184 B`, `<= 184 KiB` on 64-bit; drained to `0 B` on idle
/// `rest()`).
const MAX_EL_COLD_POOL_LEN: usize = 1_024;

/// Maximum recycled `Rc<ElColdSlotInner>` allocations retained in TLS for `El::cold` (`~248 B`
/// payload + `16 B` `Rc` header + `8 B` `Vec` slot, `~1.1 MiB` on 64-bit; trimmed to `64` on `trim_unused` and drained to `0 B` on
/// idle `rest()`).
const MAX_EL_COLD_SLOT_POOL_LEN: usize = 4_096;

/// Maximum recycled `Rc<ElRare>` allocations retained in TLS (`~1,136 B` payload + `16 B` `Rc`
/// header + `8 B` `Vec` slot, `<= 640 KiB` on 64-bit; drained to `0 B` on idle `rest()`).
const MAX_EL_RARE_POOL_LEN: usize = 512;

const PRESET_TRANSITION_MASK: u8 = 0b0011;
const PRESET_INSTANT_FRAME: u8 = 1 << 2;
const PRESET_INSTANT_OPACITY: u8 = 1 << 3;
/// Non-empty combinations of `(transition_preset: 0..=3) × instant_frame × instant_opacity`.
const SHARED_PRESET_COUNT: usize = 15;

struct SharedTransitionCache {
    slots: [Option<Rc<ElColdSlotInner>>; SHARED_PRESET_COUNT],
    hook_registered: bool,
}

impl SharedTransitionCache {
    const fn new() -> Self {
        Self { slots: [const { None }; SHARED_PRESET_COUNT], hook_registered: false }
    }
}

rune_core::tls::thread_local! {
    static EL_COLD_POOL: RefCell<ColdRcPool<ElCold>> =
        const { RefCell::new(ColdRcPool::new(&COLD_POOL_GAUGE)) };
    static EL_COLD_SLOT_POOL: RefCell<ColdRcPool<ElColdSlotInner>> =
        const { RefCell::new(ColdRcPool::new(&COLD_POOL_GAUGE)) };
    static EL_RARE_POOL: RefCell<ColdRcPool<ElRare>> =
        const { RefCell::new(ColdRcPool::new(&COLD_POOL_GAUGE)) };
    static SHARED_TRANSITION_CACHE: RefCell<SharedTransitionCache> =
        const { RefCell::new(SharedTransitionCache::new()) };
}

#[inline]
const fn effect_eq_bits(a: &Effect, b: &Effect) -> bool {
    let Effect {
        opacity: ao,
        scale: as_,
        anchor: Vec2 { x: aax, y: aay },
        offset: Vec2 { x: aox, y: aoy },
        offset_fraction: Vec2 { x: afx, y: afy },
        blur: ab,
        reveal: ar,
        small_scale: ass,
        draw: ad,
        opacity_window: (aw0, aw1),
    } = *a;
    let Effect {
        opacity: bo,
        scale: bs,
        anchor: Vec2 { x: bax, y: bay },
        offset: Vec2 { x: box_, y: boy },
        offset_fraction: Vec2 { x: bfx, y: bfy },
        blur: bb,
        reveal: br,
        small_scale: bss,
        draw: bd,
        opacity_window: (bw0, bw1),
    } = *b;
    let reveal_eq = match (ar, br) {
        (None, None) => true,
        (Some(Reveal { edge: ae, feather: af }), Some(Reveal { edge: be, feather: bf })) => {
            (ae as u8) == (be as u8) && af.to_bits() == bf.to_bits()
        }
        _ => false,
    };
    ao.to_bits() == bo.to_bits()
        && as_.to_bits() == bs.to_bits()
        && aax.to_bits() == bax.to_bits()
        && aay.to_bits() == bay.to_bits()
        && aox.to_bits() == box_.to_bits()
        && aoy.to_bits() == boy.to_bits()
        && afx.to_bits() == bfx.to_bits()
        && afy.to_bits() == bfy.to_bits()
        && ab.to_bits() == bb.to_bits()
        && reveal_eq
        && ass == bss
        && ad.to_bits() == bd.to_bits()
        && aw0.to_bits() == bw0.to_bits()
        && aw1.to_bits() == bw1.to_bits()
}

fn clear_shared_transition_slots() {
    let drained = SHARED_TRANSITION_CACHE
        .try_with(|cell| {
            let mut cache = cell.try_borrow_mut().ok()?;
            Some(std::mem::take(&mut cache.slots))
        })
        .ok()
        .flatten();
    if let Some(slots) = drained {
        // Discard `ElRare` directly so rest-hook registration order cannot re-populate `EL_RARE_POOL`.
        for mut rc in slots.into_iter().flatten() {
            if let Some(ElColdSlotInner::Cold(c)) = Rc::get_mut(&mut rc) {
                c.rare.discard();
            }
        }
    }
}

#[cold]
#[inline(never)]
fn register_shared_transition_hook_cold() {
    rune_core::rest_hooks::register_thread_rest_hook(clear_shared_transition_slots);
    rune_core::rest_hooks::register_thread_trim_hook(clear_shared_transition_slots);
}

#[cold]
#[inline(never)]
fn build_shared_preset_slot(key: u8) -> Rc<ElColdSlotInner> {
    debug_assert!((1..=SHARED_PRESET_COUNT as u8).contains(&key));
    let mut cold = ElCold::EMPTY.clone();
    cold.rare.transition = match key & PRESET_TRANSITION_MASK {
        1 => Some(Box::new(Transition::none())),
        2 => Some(Box::new(Transition::identity())),
        3 => Some(Box::new(Transition::opacity())),
        _ => None,
    };
    if key & PRESET_INSTANT_FRAME != 0 {
        cold.rare.frame_motion = Some(Box::new(Anim::INSTANT));
    }
    if key & PRESET_INSTANT_OPACITY != 0 {
        cold.rare.opacity_motion = Some(Box::new(Anim::INSTANT));
    }
    Rc::new(ElColdSlotInner::Cold(cold))
}

fn shared_preset_slot(key: u8) -> Option<Rc<ElColdSlotInner>> {
    let idx = usize::from(key.checked_sub(1)?);
    if idx >= SHARED_PRESET_COUNT {
        return None;
    }
    let existing = SHARED_TRANSITION_CACHE
        .try_with(|cell| cell.try_borrow().ok()?.slots[idx].as_ref().map(Rc::clone))
        .ok()
        .flatten();
    if existing.is_some() {
        return existing;
    }
    let built = build_shared_preset_slot(key);
    let mut need_hook = false;
    let mut installed = None;
    SHARED_TRANSITION_CACHE
        .try_with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut() {
                if !cache.hook_registered {
                    cache.hook_registered = true;
                    need_hook = true;
                }
                let entry = cache.slots[idx].get_or_insert_with(|| Rc::clone(&built));
                installed = Some(Rc::clone(entry));
            }
        })
        .ok();
    if need_hook {
        register_shared_transition_hook_cold();
    }
    installed
}

fn shared_preset_key_of_slot(rc: &Rc<ElColdSlotInner>) -> Option<u8> {
    if matches!(rc.as_ref(), ElColdSlotInner::Memo(_)) {
        return None;
    }
    SHARED_TRANSITION_CACHE
        .try_with(|cell| {
            cell.try_borrow().ok()?.slots.iter().enumerate().find_map(|(i, s)| {
                s.as_ref().is_some_and(|e| Rc::ptr_eq(e, rc)).then_some((i + 1) as u8)
            })
        })
        .ok()
        .flatten()
}

#[inline]
fn shared_instant_motion_only(rc: &Rc<ElColdSlotInner>) -> Option<(bool, bool)> {
    const KEYS: [u8; 3] = [
        PRESET_INSTANT_FRAME,
        PRESET_INSTANT_OPACITY,
        PRESET_INSTANT_FRAME | PRESET_INSTANT_OPACITY,
    ];
    SHARED_TRANSITION_CACHE
        .try_with(|cell| {
            let cache = cell.try_borrow().ok()?;
            KEYS.into_iter().find_map(|k| {
                cache.slots[usize::from(k - 1)]
                    .as_ref()
                    .is_some_and(|e| Rc::ptr_eq(e, rc))
                    .then_some((k & PRESET_INSTANT_FRAME != 0, k & PRESET_INSTANT_OPACITY != 0))
            })
        })
        .ok()
        .flatten()
}

fn shared_preset_key_of_rare(rare: &Cold<ElRare>) -> Option<u8> {
    SHARED_TRANSITION_CACHE
        .try_with(|cell| {
            cell.try_borrow().ok()?.slots.iter().enumerate().find_map(|(i, s)| {
                matches!(
                    s.as_deref(),
                    Some(ElColdSlotInner::Cold(c)) if Cold::ptr_eq(&c.rare, rare)
                )
                .then_some((i + 1) as u8)
            })
        })
        .ok()
        .flatten()
}

fn clear_el_cold_pool() {
    clear_cold_rc_pool(&EL_COLD_POOL);
}

fn trim_el_cold_pool() {
    trim_cold_rc_pool(&EL_COLD_POOL);
}

fn clear_el_cold_slot_pool() {
    clear_cold_rc_pool(&EL_COLD_SLOT_POOL);
}

fn trim_el_cold_slot_pool() {
    trim_cold_rc_pool(&EL_COLD_SLOT_POOL);
}

fn clear_el_rare_pool() {
    clear_cold_rc_pool(&EL_RARE_POOL);
}

fn trim_el_rare_pool() {
    trim_cold_rc_pool(&EL_RARE_POOL);
}

impl ElRare {
    #[inline]
    fn is_secure(&self) -> bool {
        self.portal.as_deref().and_then(|p| p.meta.as_ref()).is_some_and(crate::el::PortalMeta::owner_in_secure)
    }
}

impl ElCold {
    #[inline]
    fn is_secure(&self) -> bool {
        self.a11y.secure
            || self.input.as_deref().is_some_and(|i| i.secure || i.edit.is_secure())
            || self.rare.get().is_some_and(ElRare::is_secure)
    }

    /// Drops uniquely-owned pooled child tiers directly without parking them into TLS pools.
    #[inline]
    pub(crate) fn discard_secure_tiers(&mut self) {
        self.rare.discard();
        self.focus.discard();
        if let Some(more) = self.a11y.more.take() {
            more.discard();
        }
    }
}

#[inline]
fn alloc_el_cold_slot_rc() -> Rc<ElColdSlotInner> {
    pop_cold_rc(&EL_COLD_SLOT_POOL)
        .unwrap_or_else(|| Rc::new(ElColdSlotInner::Cold(ElCold::EMPTY.clone())))
}

#[inline]
fn alloc_el_cold_slot_with(cold: ElCold) -> Rc<ElColdSlotInner> {
    let mut rc = alloc_el_cold_slot_rc();
    if let Some(ElColdSlotInner::Cold(slot)) = Rc::get_mut(&mut rc) {
        *slot = cold;
        return rc;
    }
    Rc::new(ElColdSlotInner::Cold(cold))
}

#[inline]
fn park_el_cold_slot_rc(rc: Rc<ElColdSlotInner>) {
    park_cold_rc(
        &EL_COLD_SLOT_POOL,
        rc,
        MAX_EL_COLD_SLOT_POOL_LEN,
        clear_el_cold_slot_pool,
        trim_el_cold_slot_pool,
    );
}

fn recycle_el_cold_slot_rc(mut rc: Rc<ElColdSlotInner>) {
    let Some(ElColdSlotInner::Cold(slot)) = Rc::get_mut(&mut rc) else {
        return;
    };
    if slot.is_secure() {
        slot.discard_secure_tiers();
        return;
    }
    *slot = ElCold::EMPTY.clone();
    park_el_cold_slot_rc(rc);
}
impl Empty for ElCold {
    const EMPTY: &'static Self = &ElCold {
        rare: Cold::NONE,
        focus: Cold::NONE,
        memo: None,
        input: None,
        a11y: A11y::EMPTY,
        label: None,
        help: None,
        trace_name: None,
        trace_namespace: None,
        time_scale: 1.0,
        scroll: None,
        scroll_axes: ScrollAxes::Y,
        help_cut: false,
        help_open: false,
        help_side: None,
        selection_enabled: None,
        trailing_space_on_double_click: None,
        freeze_while_selected: None,
    };

    const RECYCLES: bool = true;

    #[inline]
    fn alloc_cold_rc() -> Rc<Self> {
        pop_cold_rc(&EL_COLD_POOL).unwrap_or_else(|| Rc::new(Self::EMPTY.clone()))
    }

    fn recycle_cold_rc(mut rc: Rc<Self>) {
        let Some(slot) = Rc::get_mut(&mut rc) else {
            return;
        };
        if slot.is_secure() {
            slot.discard_secure_tiers();
            return;
        }
        *slot = Self::EMPTY.clone();
        park_cold_rc(
            &EL_COLD_POOL,
            rc,
            MAX_EL_COLD_POOL_LEN,
            clear_el_cold_pool,
            trim_el_cold_pool,
        );
    }

    #[inline(never)]
    fn drop_cold_rc(rc: Rc<Self>) {
        if Rc::strong_count(&rc) == 1 && Rc::weak_count(&rc) == 0 {
            Self::recycle_cold_rc(rc);
        }
    }

    #[cold]
    #[inline(never)]
    fn make_mut_slow(rc: &mut Rc<Self>) -> &mut Self {
        Rc::make_mut(rc)
    }
}

impl Empty for ElRare {
    const EMPTY: &'static Self = &ElRare {
        looping: None, loop_times: None, transition: None, motion: None,
        ride_bottom: None, role: "group", live: Vec::new(), above: None, above_boundary: None,
        portal: None, span_y_of: None, frame_motion: None, opacity_motion: None, lead: None,
        animated_changes: false, unmirrored: false, lang: None, width_leads: false, instant_entrances: false, mount_whole: false, modal_exempt: false, option_as_alt: OptionAsAlt::None,
        ime_purpose: ImePurpose::Normal, window_drag_cold: WindowDrag::None, transition_motion: None,
        transition_opacity_motion: None, enter_in_instant: false, matched: None,
        matched_motion: None, wheel_scrolls: None, stick_bottom_stop: None, scroll_snap: None,
        on_path: None, sticky: None,
        scroll_edges: ScrollEdges {
            fade: 0.0, fade_style: crate::el::FadeStyle::SMOOTH, margin: 0.0,
            anchor: 0, no_anchor: false, resize_proportion: false, x_wheel: false,
            drag_auto_scroll: None,
            overscroll_x: crate::el::OverscrollBehavior::Auto,
            overscroll_y: crate::el::OverscrollBehavior::Auto,
            keyboard_dismiss: crate::el::KeyboardDismissMode::None,
            always_bounce: 0,
        },
        growth: None, virtual_estimate: None, virtual_axis: None, virtual_grid: None,
        virtual_grid_full_rows: None,
        virtual_rows: None, virtual_rows_version: None, virtual_rows_prefix_version: None, virtual_rows_append_only: false,
        virtual_selection_skip_eager: false, virtual_overscan: None, virtual_keep_mounted_up_to: 0, virtual_fill: crate::el::VirtualFill::Budgeted, virtual_row_heights: None,
        virtual_row_heights_version: None, virtual_row_estimates: None,
        virtual_row_estimates_version: None, virtual_row_set_pos: None, virtual_row_labels: None,
        virtual_sticky_headers: None, virtual_visible_inset: None, virtual_items: None, retained: None, retained_layer: None,
        expanded_memo: None, memo_identity: None, virtual_flat: VirtualFlat::None, glide: None,
        help_icons: Vec::new(), help_cut_target: None, help_cut_rest: 0, help_delay: None,
        help_anchor: None, large_content: None, material: None, native_view: None, aspect_fit: 0.0, list_disc: None,
        data: Vec::new(),
        #[cfg(debug_assertions)]
        scroll_source: None,
        #[cfg(debug_assertions)]
        virtual_source: None,
        #[cfg(debug_assertions)]
        virtual_append_source: None,
        #[cfg(debug_assertions)]
        virtual_items_source: None,
    };

    const RECYCLES: bool = true;

    #[inline]
    fn alloc_cold_rc() -> Rc<Self> {
        pop_cold_rc(&EL_RARE_POOL).unwrap_or_else(|| Rc::new(Self::EMPTY.clone()))
    }

    fn recycle_cold_rc(mut rc: Rc<Self>) {
        let Some(slot) = Rc::get_mut(&mut rc) else {
            return;
        };
        if slot.is_secure() {
            return;
        }
        // Reset strictly outside any TLS borrow so nested `Drop`s (portals, memos, `data`)
        // cannot re-enter `EL_RARE_POOL`.
        *slot = Self::EMPTY.clone();
        park_cold_rc(
            &EL_RARE_POOL,
            rc,
            MAX_EL_RARE_POOL_LEN,
            clear_el_rare_pool,
            trim_el_rare_pool,
        );
    }

    #[inline(never)]
    fn drop_cold_rc(rc: Rc<Self>) {
        if Rc::strong_count(&rc) == 1 && Rc::weak_count(&rc) == 0 {
            Self::recycle_cold_rc(rc);
        }
    }

    #[cold]
    #[inline(never)]
    fn make_mut_slow(rc: &mut Rc<Self>) -> &mut Self {
        Rc::make_mut(rc)
    }
}

/// Backing storage behind [`ElColdSlot`], unifying `Cold<ElCold>` and `Option<Rc<Built>>` into
/// one 8-byte slot on [`El`](crate::El) with a single `Rc` allocation for both cold elements and
/// cached `memo` / `region` / `cached` placeholders (attaching via one `Rc::clone` with zero heap
/// allocations on steady memo hits).
#[allow(clippy::large_enum_variant)]
#[doc(hidden)] pub enum ElColdSlotInner {
    Cold(ElCold),
    Memo(crate::memo::Built),
}

#[inline]
fn make_cold_mut(rc: &mut Rc<ElColdSlotInner>) -> &mut ElCold {
    if Rc::get_mut(rc).is_none() {
        let ElColdSlotInner::Cold(c) = rc.as_ref() else {
            unreachable!("make_cold_mut called on Memo");
        };
        *rc = alloc_el_cold_slot_with(c.clone());
    }
    match Rc::get_mut(rc) {
        Some(ElColdSlotInner::Cold(c)) => c,
        _ => unreachable!("make_cold_mut called on Memo"),
    }
}

/// 8-byte cold + memo slot on [`El`](crate::El).
#[derive(Default)]
#[doc(hidden)] pub struct ElColdSlot(#[doc(hidden)] pub Option<Rc<ElColdSlotInner>>);

impl Drop for ElColdSlot {
    fn drop(&mut self) {
        if let Some(rc) = self.0.take()
            && Rc::strong_count(&rc) == 1
            && Rc::weak_count(&rc) == 0
        {
            recycle_el_cold_slot_rc(rc);
        }
    }
}

impl Clone for ElColdSlot {
    fn clone(&self) -> Self {
        let Some(rc) = &self.0 else { return Self(None) };
        let has_target = match rc.as_ref() {
            ElColdSlotInner::Cold(c) => {
                c.rare.get().is_some_and(|r| r.portal.as_deref().is_some_and(|p| p.overlay_target.is_some()))
                    || c.memo.as_deref().is_some_and(|b| b.has_overlay_target)
            }
            ElColdSlotInner::Memo(b) => b.has_overlay_target,
        };
        if has_target {
            crate::el::portal::note_overlay_target_seen();
        }
        Self(Some(Rc::clone(rc)))
    }
}

impl ElColdSlot {
    #[doc(hidden)] pub const NONE: Self = Self(None);

    /// `true` when this slot holds neither `ElCold` nor `Memo` (single null-pointer check).
    #[inline(always)]
    #[doc(hidden)] pub fn is_none(&self) -> bool { self.0.is_none() }

    #[inline(always)]
    #[doc(hidden)] pub fn get_cold_only(&self) -> Option<&ElCold> {
        match self.0.as_deref()? {
            ElColdSlotInner::Cold(c) => Some(c),
            ElColdSlotInner::Memo(_) => None,
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn get(&self) -> Option<&ElCold> {
        match self.0.as_deref()? {
            ElColdSlotInner::Cold(c) => Some(c),
            ElColdSlotInner::Memo(b) => {
                debug_assert!(
                    !matches!(b.root.cold.0.as_deref(), Some(ElColdSlotInner::Memo(_))),
                    "Built::root.cold must never hold a nested Memo slot"
                );
                b.root.cold.get_cold_only()
            }
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.get().is_none()
    }

    /// Bit-exact equality for [`Transition`], matching `rune-motion`'s `TransitionKey` so signed
    /// zero (`-0.0` vs `0.0`) and `NaN` payloads never collapse into canonical presets or skip
    /// overwrites. Every field is destructured exhaustively so new fields cannot be skipped.
    #[inline]
    #[doc(hidden)] pub const fn transition_eq_bits(a: &Transition, b: &Transition) -> bool {
        let Transition {
            insertion: ai,
            removal: ar,
            pop_layout: ap,
            springs: SpringPair {
                enter: Spring { duration: aed, bounce: aeb },
                exit: Spring { duration: axd, bounce: axb },
            },
        } = *a;
        let Transition {
            insertion: bi,
            removal: br,
            pop_layout: bp,
            springs: SpringPair {
                enter: Spring { duration: bed, bounce: beb },
                exit: Spring { duration: bxd, bounce: bxb },
            },
        } = *b;
        effect_eq_bits(&ai, &bi)
            && effect_eq_bits(&ar, &br)
            && ap == bp
            && aed.to_bits() == bed.to_bits()
            && aeb.to_bits() == beb.to_bits()
            && axd.to_bits() == bxd.to_bits()
            && axb.to_bits() == bxb.to_bits()
    }

    /// Returns `1` (`none`), `2` (`identity`), `3` (`opacity`), or `0` (custom) using bit-exact
    /// [`Self::transition_eq_bits`] comparison.
    #[inline]
    #[doc(hidden)] pub fn transition_preset_tag(t: &Transition) -> u8 {
        if Self::transition_eq_bits(t, &Transition::none()) {
            1
        } else if Self::transition_eq_bits(t, &Transition::identity()) {
            2
        } else if Self::transition_eq_bits(t, &Transition::opacity()) {
            3
        } else {
            0
        }
    }

    /// Bit-exact equality against [`Anim::INSTANT`], preserving signed zero (`-0.0`), `NaN`, and
    /// any non-default `blend`, `velocity`, `token`, `preserve_reduced_easing`, or `rest_within`
    /// on the boxed heap path. Every field is destructured exhaustively so new fields fail to
    /// compile until handled.
    #[inline]
    #[doc(hidden)] pub const fn anim_eq_instant_bits(a: &Anim) -> bool {
        let Anim {
            curve,
            delay,
            blend,
            velocity,
            token,
            preserve_reduced_easing,
            rest_within,
        } = *a;
        matches!(curve, Curve::Instant)
            && delay.to_bits() == 0.0f32.to_bits()
            && matches!(blend, Blend::Auto)
            && matches!(velocity, Velocity::Inherit)
            && token == 0
            && !preserve_reduced_easing
            && rest_within.is_none()
    }

    /// Returns `Some((instant_frame, instant_opacity))` when this slot holds either nothing or a
    /// cached per-thread singleton containing only instant `frame_motion` / `opacity_motion` (no
    /// `transition`, no other `ElCold`/`ElRare` fields, and no `Memo`). Returns `None` otherwise
    /// (including `Memo` or after the TLS cache was trimmed/drained).
    #[inline(always)]
    #[doc(hidden)] pub fn plain_instant_motion(&self) -> Option<(bool, bool)> {
        let Some(rc) = self.0.as_ref() else {
            return Some((false, false));
        };
        if matches!(rc.as_ref(), ElColdSlotInner::Memo(_)) {
            return None;
        }
        shared_instant_motion_only(rc)
    }

    /// Stores `t`, sharing a per-thread singleton slot/rare payload for the zero-argument presets
    /// (`Transition::none`, `Transition::identity`, `Transition::opacity`) combined with instant
    /// `frame_motion` / `opacity_motion`, so repeated builders allocate `0 B` after warmup while
    /// preserving exact `ElCold`/`ElRare` visibility.
    #[inline]
    #[doc(hidden)] pub fn set_transition(&mut self, t: Transition) {
        if self
            .rare_get()
            .and_then(|r| r.transition.as_deref())
            .is_some_and(|cur| Self::transition_eq_bits(cur, &t))
        {
            return;
        }
        let tag = Self::transition_preset_tag(&t);
        if tag != 0 && self.set_shared_preset(PRESET_TRANSITION_MASK, tag) {
            return;
        }
        self.get_mut().transition = Some(Box::new(t));
    }

    /// Stores `a` as `El::frame_motion`, sharing a per-thread singleton slot/rare payload when
    /// `a` is bit-identical to [`Anim::INSTANT`] (including `Anim::from(Spring::NONE)`).
    #[inline]
    #[doc(hidden)] pub fn set_frame_motion(&mut self, a: Anim) {
        if Self::anim_eq_instant_bits(&a) {
            if self
                .rare_get()
                .and_then(|r| r.frame_motion.as_deref())
                .is_some_and(Self::anim_eq_instant_bits)
            {
                return;
            }
            if self.set_shared_preset(0, PRESET_INSTANT_FRAME) {
                return;
            }
        }
        self.get_mut().frame_motion = Some(Box::new(a));
    }

    /// Stores `a` as `El::opacity_motion`, sharing a per-thread singleton slot/rare payload when
    /// `a` is bit-identical to [`Anim::INSTANT`] (including `Anim::from(Spring::NONE)`).
    #[inline]
    #[doc(hidden)] pub fn set_opacity_motion(&mut self, a: Anim) {
        if Self::anim_eq_instant_bits(&a) {
            if self
                .rare_get()
                .and_then(|r| r.opacity_motion.as_deref())
                .is_some_and(Self::anim_eq_instant_bits)
            {
                return;
            }
            if self.set_shared_preset(0, PRESET_INSTANT_OPACITY) {
                return;
            }
        }
        self.get_mut().opacity_motion = Some(Box::new(a));
    }

    #[inline(never)]
    fn set_shared_preset(&mut self, clear_mask: u8, set_bits: u8) -> bool {
        let slot_key = match self.0.as_ref() {
            None => Some(0),
            Some(rc) => shared_preset_key_of_slot(rc),
        };
        if let Some(cur_key) = slot_key {
            let new_key = (cur_key & !clear_mask) | set_bits;
            if let Some(shared) = shared_preset_slot(new_key) {
                self.0 = Some(shared);
                return true;
            }
            return false;
        }
        let c = self.get_mut();
        let rare_key = if c.rare.is_empty() {
            Some(0)
        } else {
            shared_preset_key_of_rare(&c.rare)
        };
        if let Some(cur_key) = rare_key {
            let new_key = (cur_key & !clear_mask) | set_bits;
            if let Some(shared) = shared_preset_slot(new_key)
                && let ElColdSlotInner::Cold(sc) = shared.as_ref()
            {
                c.rare = sc.rare.clone();
                return true;
            }
        }
        false
    }

    #[inline] pub(crate) fn is_secure_cold(&self) -> bool { self.get().is_some_and(ElCold::is_secure) }
    /// Drops the inner `Rc` directly without returning it to the recycle pool.
    #[inline] #[doc(hidden)] pub fn discard(&mut self) { drop(self.0.take()); }

    #[inline(always)]
    #[doc(hidden)] pub fn memo_ref(&self) -> Option<&crate::memo::Built> {
        match self.0.as_deref()? {
            ElColdSlotInner::Memo(b) => Some(b),
            ElColdSlotInner::Cold(c) => c.memo.as_deref(),
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn has_memo(&self) -> bool {
        self.memo_ref().is_some()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn memo_clone(&self) -> Option<crate::memo::BuiltRc> {
        let rc = self.0.as_ref()?;
        match rc.as_ref() {
            ElColdSlotInner::Memo(_) => Some(crate::memo::BuiltRc::from_inner(Rc::clone(rc))),
            ElColdSlotInner::Cold(c) => c.memo.clone(),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn set_memo(&mut self, built: crate::memo::BuiltRc) {
        if Self::cold_ptr_eq(self, &built.root.cold) {
            self.0 = Some(built.0);
        } else {
            self.get_mut().memo = Some(built);
        }
    }

    #[doc(hidden)] pub fn take_memo(&mut self) -> Option<crate::memo::BuiltRc> {
        let is_memo = match self.0.as_deref()? {
            ElColdSlotInner::Memo(_) => true,
            ElColdSlotInner::Cold(c) => {
                c.memo.as_ref()?;
                false
            }
        };
        if is_memo {
            let rc = self.0.take()?;
            let built = crate::memo::BuiltRc::from_inner(rc);
            self.0 = built.root.cold.0.clone();
            Some(built)
        } else {
            make_cold_mut(self.0.as_mut()?).memo.take()
        }
    }

    #[doc(hidden)] pub fn get_mut(&mut self) -> &mut ElCold {
        if matches!(self.0.as_deref(), Some(ElColdSlotInner::Memo(_))) {
            let Some(rc) = self.0.take() else {
                unreachable!()
            };
            let built = crate::memo::BuiltRc::from_inner(rc);
            let mut cold = built
                .root
                .cold
                .get_cold_only()
                .cloned()
                .unwrap_or_else(|| ElCold::EMPTY.clone());
            cold.memo = Some(built);
            self.0 = Some(alloc_el_cold_slot_with(cold));
        }
        let rc = self.0.get_or_insert_with(alloc_el_cold_slot_rc);
        make_cold_mut(rc)
    }

    #[inline]
    #[doc(hidden)] pub fn get_mut_if_some(&mut self) -> Option<&mut ElCold> {
        self.get()?;
        Some(self.get_mut())
    }

    #[inline(always)]
    #[doc(hidden)] pub fn rare_get(&self) -> Option<&ElRare> {
        self.get().and_then(|c| c.rare.get())
    }

    #[inline]
    #[doc(hidden)] pub fn rare_get_mut_if_some(&mut self) -> Option<&mut ElRare> {
        self.rare_get()?;
        self.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
    }

    #[doc(hidden)] pub fn into_owned(self) -> ElCold { self.into_owned_with(true) }
    #[doc(hidden)] pub fn into_owned_unpooled(self) -> ElCold { self.into_owned_with(false) }
    fn into_owned_with(mut self, allow_recycle: bool) -> ElCold {
        match self.0.take() {
            None => ElCold::EMPTY.clone(),
            Some(mut rc) => match Rc::get_mut(&mut rc) {
                Some(ElColdSlotInner::Cold(c)) => {
                    let out = std::mem::replace(c, ElCold::EMPTY.clone());
                    if allow_recycle && !out.is_secure() {
                        park_el_cold_slot_rc(rc);
                    }
                    out
                }
                _ => match Rc::try_unwrap(rc) {
                    Ok(ElColdSlotInner::Cold(c)) => c,
                    Ok(ElColdSlotInner::Memo(b)) => b
                        .root
                        .cold
                        .get_cold_only()
                        .cloned()
                        .unwrap_or_else(|| ElCold::EMPTY.clone()),
                    Err(shared) => match shared.as_ref() {
                        ElColdSlotInner::Cold(c) => c.clone(),
                        ElColdSlotInner::Memo(b) => b
                            .root
                            .cold
                            .get_cold_only()
                            .cloned()
                            .unwrap_or_else(|| ElCold::EMPTY.clone()),
                    },
                },
            },
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn cold_ptr_eq(a: &Self, b: &Self) -> bool {
        match (a.get(), b.get()) {
            (None, None) => true,
            (Some(x), Some(y)) => std::ptr::eq(x, y),
            _ => false,
        }
    }
}

impl std::ops::Deref for ElColdSlot {
    type Target = ElCold;
    #[inline(always)]
    fn deref(&self) -> &ElCold {
        self.get().unwrap_or(ElCold::EMPTY)
    }
}

impl std::ops::DerefMut for ElColdSlot {
    #[inline]
    fn deref_mut(&mut self) -> &mut ElCold {
        self.get_mut()
    }
}

/// Maximum inline UTF-8 key bytes stored directly inside [`ElKey`] (`15 B` in debug 64-bit
/// alongside `Location`, `22 B` in release 64-bit; `7 B` / `10 B` on 32-bit/`wasm32`).
#[cfg(debug_assertions)]
#[doc(hidden)] pub const EL_KEY_INLINE_CAP: usize = crate::runtime::NodeKey::INLINE_CAP;
#[cfg(all(not(debug_assertions), target_pointer_width = "64"))]
#[doc(hidden)] pub const EL_KEY_INLINE_CAP: usize = 22;
#[cfg(all(not(debug_assertions), not(target_pointer_width = "64")))]
#[doc(hidden)] pub const EL_KEY_INLINE_CAP: usize = 10;

#[cfg(not(debug_assertions))]
#[derive(Clone)]
enum ElKeyRepr {
    None,
    Shared(Rc<str>),
    /// Invariant: `len as usize <= EL_KEY_INLINE_CAP` and every byte in `buf[len as usize..]` is
    /// `0` (maintained by `el_key_inline_repr` and `set_from_row_key`), so `ElKey::key_hash` can
    /// hash the first two 8-byte words directly when `len <= 16`.
    Inline { len: u8, buf: [u8; EL_KEY_INLINE_CAP] },
}
#[cfg(not(debug_assertions))]
#[inline(always)]
fn el_key_inline_str(len: u8, buf: &[u8; EL_KEY_INLINE_CAP]) -> &str { std::str::from_utf8(&buf[..(len as usize).min(EL_KEY_INLINE_CAP)]).unwrap_or("") }
#[cfg(not(debug_assertions))]
#[inline]
fn el_key_inline_repr(key: &str) -> ElKeyRepr {
    debug_assert!(key.len() <= EL_KEY_INLINE_CAP);
    let mut buf = [0u8; EL_KEY_INLINE_CAP];
    buf[..key.len()].copy_from_slice(key.as_bytes());
    ElKeyRepr::Inline { len: key.len() as u8, buf }
}
#[cfg(not(debug_assertions))]
#[cold]
#[inline(never)]
fn drop_shared_key_cold(old: Rc<str>) {
    drop(old);
}

#[inline(always)]
fn hash_key_words(w0: u64, w1: u64, len: usize) -> u64 {
    const SEED1: u64 = 0x243f_6a88_85a3_08d3;
    const SEED2: u64 = 0x1319_8a2e_0370_7344;
    let full = u128::from(w0 ^ SEED1).wrapping_mul(u128::from(w1 ^ SEED2 ^ (len as u64)));
    (full as u64) ^ ((full >> 64) as u64) ^ (len as u64)
}

#[cold]
#[inline(never)]
fn hash_key_bytes_cold(bytes: &[u8]) -> u64 {
    use std::hash::Hasher;
    if bytes.len() <= 16 {
        let mut buf = [0u8; 16];
        buf[..bytes.len()].copy_from_slice(bytes);
        let w0 = u64::from_le_bytes([buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7]]);
        let w1 = u64::from_le_bytes([buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15]]);
        return hash_key_words(w0, w1, bytes.len());
    }
    let mut h = rune_core::fx::FxHasher::default();
    h.write(bytes); // no `str::hash` 0xff terminator needed for single-key fingerprints
    h.finish()
}

/// Optional sibling key (`El::key`), storing short UTF-8 keys inline and longer or memo-shared
/// keys as `Rc<str>` within a three-word footprint (`24 B` on 64-bit, `12 B` on 32-bit) so
/// `size_of::<El>() == 160` in both debug (carrying caller `Location`) and release.
#[derive(Clone)]
#[doc(hidden)] pub struct ElKey {
    #[cfg(debug_assertions)]
    inner: crate::runtime::NodeKey,
    #[cfg(debug_assertions)]
    source: Option<&'static std::panic::Location<'static>>,
    #[cfg(not(debug_assertions))]
    repr: ElKeyRepr,
}

const _: () = assert!(std::mem::size_of::<ElKey>() == std::mem::size_of::<Option<String>>());

impl ElKey {
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub const INLINE_CAP: usize = EL_KEY_INLINE_CAP;
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub const NONE: Self = Self { inner: crate::runtime::NodeKey::NONE, source: None };
    #[cfg(not(debug_assertions))]
    #[doc(hidden)] pub const NONE: Self = Self { repr: ElKeyRepr::None };

    #[inline(always)]
    #[doc(hidden)] pub fn as_deref(&self) -> Option<&str> {
        #[cfg(debug_assertions)] { self.inner.as_deref() }
        #[cfg(not(debug_assertions))]
        match &self.repr { ElKeyRepr::None => None, ElKeyRepr::Shared(rc) => Some(rc), ElKeyRepr::Inline { len, buf } => Some(el_key_inline_str(*len, buf)) }
    }

    /// `true` when this element carries a key (inline or shared).
    #[inline(always)]
    #[doc(hidden)] pub fn is_some(&self) -> bool {
        #[cfg(debug_assertions)] { self.inner.is_some() }
        #[cfg(not(debug_assertions))] { !matches!(self.repr, ElKeyRepr::None) }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn as_bytes(&self) -> Option<&[u8]> {
        #[cfg(debug_assertions)] { self.inner.as_deref().map(str::as_bytes) }
        #[cfg(not(debug_assertions))]
        match &self.repr { ElKeyRepr::None => None, ElKeyRepr::Shared(rc) => Some(rc.as_bytes()), ElKeyRepr::Inline { len, buf } => Some(&buf[..(*len as usize).min(EL_KEY_INLINE_CAP)]) }
    }

    /// Fast non-cryptographic fingerprint of the key bytes, matching identically between inline
    /// and shared (`Rc<str>`) representations of the same byte slice.
    #[inline(always)]
    #[doc(hidden)] pub fn key_hash(&self) -> Option<u64> {
        #[cfg(all(not(debug_assertions), target_pointer_width = "64"))]
        match &self.repr {
            ElKeyRepr::None => None,
            ElKeyRepr::Inline { len, buf } => {
                let n = (*len as usize).min(EL_KEY_INLINE_CAP);
                if n <= 16 {
                    let w0 = u64::from_le_bytes([buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7]]);
                    let w1 = u64::from_le_bytes([buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15]]);
                    Some(hash_key_words(w0, w1, n))
                } else {
                    Some(hash_key_bytes_cold(&buf[..n]))
                }
            }
            ElKeyRepr::Shared(rc) => Some(hash_key_bytes_cold(rc.as_bytes())),
        }
        #[cfg(not(all(not(debug_assertions), target_pointer_width = "64")))]
        self.as_bytes().map(hash_key_bytes_cold)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn shared_rc(&self) -> Option<Rc<str>> {
        #[cfg(debug_assertions)] { self.inner.shared_rc() }
        #[cfg(not(debug_assertions))]
        match &self.repr { ElKeyRepr::Shared(rc) => Some(Rc::clone(rc)), _ => None }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn is_inline(&self) -> bool {
        #[cfg(debug_assertions)] { self.inner.is_inline() }
        #[cfg(not(debug_assertions))] { matches!(self.repr, ElKeyRepr::Inline { .. }) }
    }

    /// Borrows the key slice only when backed by a heap `Rc<str>` (`None` for `NONE` / inline).
    #[inline(always)]
    #[doc(hidden)] pub fn shared_str(&self) -> Option<&str> {
        #[cfg(debug_assertions)] { self.inner.shared_str() }
        #[cfg(not(debug_assertions))]
        match &self.repr { ElKeyRepr::Shared(rc) => Some(rc), _ => None }
    }

    #[inline]
    #[doc(hidden)] pub fn to_string_opt(&self) -> Option<String> { self.as_deref().map(str::to_owned) }

    /// Moves into a compact [`NodeKey`] for `flatten_owned`, preserving inline and `Rc<str>` keys.
    #[inline]
    #[doc(hidden)] pub fn take_node_key(&mut self) -> crate::runtime::NodeKey {
        #[cfg(debug_assertions)] { std::mem::replace(&mut self.inner, crate::runtime::NodeKey::NONE) }
        #[cfg(not(debug_assertions))]
        match std::mem::replace(&mut self.repr, ElKeyRepr::None) {
            ElKeyRepr::None => crate::runtime::NodeKey::NONE,
            ElKeyRepr::Shared(rc) => crate::runtime::NodeKey::from_rc(rc),
            ElKeyRepr::Inline { len, buf } => crate::runtime::NodeKey::from_str(el_key_inline_str(len, &buf)),
        }
    }

    /// Clones into a compact [`NodeKey`] for `flatten_ref` with zero heap allocs for inline/`Rc`.
    #[inline]
    #[doc(hidden)] pub fn to_node_key(&self) -> crate::runtime::NodeKey {
        #[cfg(debug_assertions)] { self.inner.clone() }
        #[cfg(not(debug_assertions))]
        match &self.repr {
            ElKeyRepr::None => crate::runtime::NodeKey::NONE,
            ElKeyRepr::Shared(rc) => crate::runtime::NodeKey::from_rc(Rc::clone(rc)),
            ElKeyRepr::Inline { len, buf } => crate::runtime::NodeKey::from_str(el_key_inline_str(*len, buf)),
        }
    }

    /// Takes the key as `Option<Rc<str>>` while preserving any debug caller location (for `Built::new`).
    #[inline]
    #[doc(hidden)] pub fn take_rc(&mut self) -> Option<Rc<str>> {
        #[cfg(debug_assertions)] { std::mem::replace(&mut self.inner, crate::runtime::NodeKey::NONE).into_rc() }
        #[cfg(not(debug_assertions))]
        match std::mem::replace(&mut self.repr, ElKeyRepr::None) {
            ElKeyRepr::None => None, ElKeyRepr::Shared(rc) => Some(rc),
            ElKeyRepr::Inline { len, buf } => Some(Rc::from(el_key_inline_str(len, &buf))),
        }
    }

    /// Sets the key from an [`IntoMemoKey`], storing short non-`Rc` keys inline with zero allocs.
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline]
    #[doc(hidden)] pub fn set_from_memo_key(&mut self, key: impl crate::memo::IntoMemoKey) {
        match key.try_into_rc_str() {
            Ok(rc) => self.set_rc(rc),
            Err(key) => {
                let s = key.memo_key_str();
                if s.len() <= EL_KEY_INLINE_CAP {
                    self.set_inline_str(s);
                } else {
                    self.set_long_memo_key_cold(key);
                }
            }
        }
    }

    #[cfg_attr(debug_assertions, track_caller)]
    #[cold]
    #[inline(never)]
    fn set_long_memo_key_cold(&mut self, key: impl crate::memo::IntoMemoKey) {
        self.set_rc(key.into_rc_str());
    }

    /// Sets the key from a [`RowKey`](crate::el::virtual_list::RowKey), copying already-valid
    /// inline UTF-8 bytes directly in release builds without re-running `from_utf8`.
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline]
    #[doc(hidden)] pub fn set_from_row_key(&mut self, rk: &crate::el::virtual_list::RowKey) {
        #[cfg(debug_assertions)]
        {
            self.set_from_memo_key(rk.as_str());
        }
        #[cfg(not(debug_assertions))]
        {
            let bytes = rk.as_bytes();
            if bytes.len() <= EL_KEY_INLINE_CAP {
                let mut buf = [0u8; EL_KEY_INLINE_CAP];
                buf[..bytes.len()].copy_from_slice(bytes);
                self.repr = ElKeyRepr::Inline { len: bytes.len() as u8, buf };
            } else {
                self.repr = ElKeyRepr::Shared(Rc::from(rk.as_str()));
            }
        }
    }

    #[cfg_attr(debug_assertions, track_caller)]
    #[inline]
    fn set_inline_str(&mut self, key: &str) {
        #[cfg(debug_assertions)] { self.inner = crate::runtime::NodeKey::from_str(key); self.source = Some(std::panic::Location::caller()); }
        #[cfg(not(debug_assertions))]
        if let ElKeyRepr::Shared(old) = std::mem::replace(&mut self.repr, el_key_inline_repr(key)) {
            drop_shared_key_cold(old);
        }
    }

    /// Sets the shared key text and, in debug builds, records the caller location.
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline]
    #[doc(hidden)] pub fn set_rc(&mut self, key: Rc<str>) {
        #[cfg(debug_assertions)] { self.inner = crate::runtime::NodeKey::from_rc(key); self.source = Some(std::panic::Location::caller()); }
        #[cfg(not(debug_assertions))]
        if let ElKeyRepr::Shared(old) = std::mem::replace(&mut self.repr, ElKeyRepr::Shared(key)) {
            drop_shared_key_cold(old);
        }
    }

    /// Sets the key text without altering any recorded debug caller location.
    #[inline]
    #[doc(hidden)] pub fn set_text(&mut self, key: String) {
        #[cfg(debug_assertions)] { self.inner = crate::runtime::NodeKey::from_str(&key); }
        #[cfg(not(debug_assertions))]
        { self.repr = if key.len() <= EL_KEY_INLINE_CAP { el_key_inline_repr(&key) } else { ElKeyRepr::Shared(Rc::from(key)) }; }
    }

    /// Replaces the optional shared key text without altering any recorded debug caller location.
    #[inline]
    #[doc(hidden)] pub fn replace_rc(&mut self, key: Option<Rc<str>>) {
        #[cfg(debug_assertions)] { self.inner = key.map_or(crate::runtime::NodeKey::NONE, crate::runtime::NodeKey::from_rc); }
        #[cfg(not(debug_assertions))] { self.repr = key.map_or(ElKeyRepr::None, ElKeyRepr::Shared); }
    }

    #[cfg(debug_assertions)]
    #[inline(always)]
    #[doc(hidden)] pub fn source(&self) -> Option<&'static std::panic::Location<'static>> { self.source }
}

#[cfg(test)]
mod pool_tests {
    use std::borrow::Cow;
    use std::sync::Arc;

    use super::*;
    use crate::edit::TextEdit;
    use crate::el::InputModelFlags;
    use crate::el::visuals::slot::{COLD_POOL_TRIM_KEEP, cold_rc_pool_stats};

    struct OnDrop<F: Fn() + Send + Sync>(F);
    impl<F: Fn() + Send + Sync> Drop for OnDrop<F> {
        fn drop(&mut self) {
            (self.0)();
        }
    }

    fn populate_non_secure(c: &mut ElCold) {
        c.rare.role = "button";
        c.focus.enabled = true;
        c.input = Some(Box::new(InputSpec::new(TextEdit::new("hello"), InputModelFlags::default())));
        c.a11y.level = Some(2);
        c.a11y.disabled = true;
        c.label = Some(Cow::Owned("lbl".into()));
        c.help = Some("tip".into());
        c.trace_name = Some("tn");
        c.trace_namespace = Some(("ns", "item"));
        c.time_scale = 2.5;
        c.scroll = Some(ScrollSpec::stick_bottom());
        c.scroll_axes = ScrollAxes::Both;
        c.help_cut = true;
        c.help_open = true;
        c.help_side = Some(crate::Side::Top);
        c.selection_enabled = Some(false);
        c.trailing_space_on_double_click = Some(true);
        c.freeze_while_selected = Some(true);
    }

    fn assert_is_empty(c: &ElCold) {
        assert!(c.rare.is_empty());
        assert!(c.focus.is_empty());
        assert!(c.memo.is_none());
        assert!(c.input.is_none());
        assert_eq!(c.a11y, A11y::EMPTY);
        assert_eq!(c.label, None);
        assert_eq!(c.help, None);
        assert_eq!(c.trace_name, None);
        assert_eq!(c.trace_namespace, None);
        assert_eq!(c.time_scale, 1.0);
        assert_eq!(c.scroll, None);
        assert_eq!(c.scroll_axes, ScrollAxes::Y);
        assert!(!c.help_cut);
        assert!(!c.help_open);
        assert_eq!(c.help_side, None);
        assert_eq!(c.selection_enabled, None);
        assert_eq!(c.trailing_space_on_double_click, None);
        assert_eq!(c.freeze_while_selected, None);
    }

    #[test]
    fn el_cold_and_slot_recycle_pointer_and_reset_fields() {
        clear_el_cold_pool();
        clear_el_cold_slot_pool();

        let cold_addr = {
            let mut c: Cold<ElCold> = Cold::NONE;
            populate_non_secure(&mut c);
            std::ptr::from_ref(c.get().unwrap()).addr()
        };
        assert_eq!(cold_rc_pool_stats(&EL_COLD_POOL).0, 1);

        let mut reused: Cold<ElCold> = Cold::NONE;
        let reused_ref: &ElCold = &mut *reused;
        assert_eq!(std::ptr::from_ref(reused_ref).addr(), cold_addr);
        assert_is_empty(&reused);
        drop(reused);

        let slot_addr = {
            let mut s = ElColdSlot::NONE;
            populate_non_secure(s.get_mut());
            std::ptr::from_ref(s.get().unwrap()).addr()
        };
        assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL).0, 1);

        let mut reused_slot = ElColdSlot::NONE;
        {
            let r = reused_slot.get_mut();
            assert_eq!(std::ptr::from_ref(r).addr(), slot_addr);
            assert_is_empty(r);
            r.label = Some(Cow::Borrowed("moved"));
        }
        let owned = reused_slot.into_owned();
        assert_eq!(owned.label.as_deref(), Some("moved"));
        assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL).0, 1);

        let mut reused_after_take = ElColdSlot::NONE;
        let take_ref: &ElCold = reused_after_take.get_mut();
        assert_eq!(std::ptr::from_ref(take_ref).addr(), slot_addr);
        assert_is_empty(&reused_after_take);
        drop(reused_after_take);

        clear_el_cold_pool();
        clear_el_cold_slot_pool();
    }

    fn mark_secure(c: &mut ElCold, kind: u8) {
        match kind {
            0 => c.a11y.secure = true,
            1 => {
                c.input = Some(Box::new(InputSpec::new(
                    TextEdit::new("pw").secure(),
                    InputModelFlags::default(),
                )));
            }
            _ => {
                let mut inp = InputSpec::new(TextEdit::new("pw"), InputModelFlags::default());
                inp.secure = true;
                c.input = Some(Box::new(inp));
            }
        }
    }

    #[test]
    fn secure_and_shared_el_cold_are_never_recycled() {
        clear_el_cold_pool();
        clear_el_cold_slot_pool();

        for kind in 0..3u8 {
            let mut c: Cold<ElCold> = Cold::NONE;
            mark_secure(&mut c, kind);
            drop(c);
            assert_eq!(cold_rc_pool_stats(&EL_COLD_POOL), (0, 0, 0), "Cold<ElCold> kind={kind}");

            let mut s = ElColdSlot::NONE;
            mark_secure(s.get_mut(), kind);
            drop(s);
            assert_eq!(
                cold_rc_pool_stats(&EL_COLD_SLOT_POOL),
                (0, 0, 0),
                "ElColdSlot drop kind={kind}"
            );

            let mut secure_take = ElColdSlot::NONE;
            mark_secure(secure_take.get_mut(), kind);
            drop(secure_take.into_owned());
            assert_eq!(
                cold_rc_pool_stats(&EL_COLD_SLOT_POOL),
                (0, 0, 0),
                "ElColdSlot into_owned kind={kind}"
            );
        }

        let mut unpooled = ElColdSlot::NONE;
        unpooled.get_mut().label = Some(Cow::Borrowed("unpooled"));
        drop(unpooled.into_owned_unpooled());
        assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL), (0, 0, 0));

        let mut shared: Cold<ElCold> = Cold::NONE;
        shared.trace_name = Some("keep");
        let clone = shared.clone();
        drop(shared);
        assert_eq!(cold_rc_pool_stats(&EL_COLD_POOL), (0, 0, 0));
        assert_eq!(clone.trace_name, Some("keep"));
        drop(clone);
        assert_eq!(cold_rc_pool_stats(&EL_COLD_POOL).0, 1);

        let mut shared_slot = ElColdSlot::NONE;
        shared_slot.get_mut().trace_name = Some("keep");
        let slot_clone = shared_slot.clone();
        drop(shared_slot);
        assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL), (0, 0, 0));
        assert_eq!(slot_clone.trace_name, Some("keep"));
        drop(slot_clone);
        assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL).0, 1);

        clear_el_cold_pool();
        clear_el_cold_slot_pool();
    }

    #[test]
    fn redacted_and_inherited_secure_el_are_never_recycled() {
        use crate::cold::SharedBox;
        use crate::el::{TextSpec, TextStr, col, el, row};

        clear_el_cold_slot_pool();
        let make_redacted = |kind: u8| {
            let mut spec = TextSpec::new(TextStr::from_static("secret"));
            match kind {
                0 => spec.redacted = true,
                1 => spec.cold.secure_revealed = true,
                _ => spec.cold.secure_concealed = true,
            }
            let mut e = el();
            e.text = Some(SharedBox::new(spec));
            e.cold_mut().label = Some(Cow::Borrowed("lbl"));
            e
        };
        let make_labeled = || {
            let mut e = el();
            e.cold_mut().label = Some(Cow::Borrowed("child"));
            e
        };

        for kind in 0..3u8 {
            drop(make_redacted(kind));
            assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL), (0, 0, 0), "direct kind={kind}");

            // 1..=4 childless leaf fast path in `recycle_children`.
            drop(row().child(make_redacted(kind)));
            assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL), (0, 0, 0), "fast-path kind={kind}");

            // > 4 batched path in `recycle_children`.
            drop(row().children((0..5).map(|_| el())).child(make_redacted(kind)));
            assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL), (0, 0, 0), "batched kind={kind}");
        }

        // Inherited secure ancestry from root `El` (shallow and nested).
        drop(col().secure().child(make_labeled()));
        assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL), (0, 0, 0));
        drop(col().secure().child(row().child(make_labeled())));
        assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL), (0, 0, 0));

        // Nested secure subtree inside a non-secure parent (both > 4 and <= 4 siblings).
        drop(row().children((0..5).map(|_| el())).child(col().secure().child(make_labeled())));
        assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL), (0, 0, 0));

        // Positive control: plain non-secure labeled `El` is recycled.
        drop(make_labeled());
        assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL).0, 1);

        clear_el_cold_slot_pool();
        crate::el::pool::clear_pool();
    }

    #[test]
    fn secure_portal_and_memo_descendants_and_text_are_never_recycled() {
        use crate::el::portal::PortalFlags;
        use crate::el::{Flow, OverlayTarget, PortalMeta, PortalSlot, col, el, pool, row, text};
        use crate::memo::Built;

        const POPOVERS: OverlayTarget = OverlayTarget::new("secure-test-popovers");
        const NESTED: OverlayTarget = OverlayTarget::new("secure-test-nested");
        let make_labeled = || {
            let mut e = el();
            e.cold_mut().label = Some(Cow::Borrowed("portal-child"));
            e
        };
        let make_owned_text = || text(String::from("inherited-secret-payload-over-22-bytes"));
        let clear_all = || {
            clear_el_cold_pool();
            clear_el_cold_slot_pool();
            pool::clear_pool();
        };
        let assert_cold_empty = |ctx: &str| {
            assert_eq!(cold_rc_pool_stats(&EL_COLD_POOL), (0, 0, 0), "EL_COLD_POOL {ctx}");
            assert_eq!(
                cold_rc_pool_stats(&EL_COLD_SLOT_POOL),
                (0, 0, 0),
                "EL_COLD_SLOT_POOL {ctx}"
            );
        };

        // Direct portal, nested under child, and nested portal inside portal (pre-flatten).
        clear_all();
        drop(col().secure().portal(POPOVERS, make_labeled()));
        assert_cold_empty("direct portal");
        drop(col().secure().child(row().portal(POPOVERS, make_labeled())));
        assert_cold_empty("child portal");
        drop(col().secure().portal(POPOVERS, row().portal(NESTED, make_labeled())));
        assert_cold_empty("nested portal");
        // Childless secure portal owner on the `<= 4` fast path and `> 4` batched path.
        drop(row().child(col().secure().portal(POPOVERS, make_labeled())));
        assert_cold_empty("fast-path portal");
        drop(
            row()
                .children((0..5).map(|_| el()))
                .child(col().secure().portal(POPOVERS, make_labeled())),
        );
        assert_cold_empty("batched portal");

        // Portal already stamped with `OWNER_IN_SECURE` dropped outside a secure parent.
        clear_all();
        let mut relocated = col().child(make_labeled()).child(make_owned_text());
        relocated.cold_mut().portal_mut().meta = Some(PortalMeta {
            target: POPOVERS,
            owner_path: Rc::from("root/secret"),
            slot: PortalSlot::Unkeyed { ordinal: 0 },
            flags: PortalFlags::from_bits(PortalFlags::OWNER_IN_SECURE),
            owner_flow: Flow::Ltr,
            owner_lang: None,
            owner_trace_namespace: None,
            owner_motion: None,
            target_escape_band: None,
        });
        drop(relocated);
        assert_cold_empty("owner_in_secure portal");
        assert_eq!(pool::text_spec_pool_len(), 0);
        assert_eq!(pool::exact_str_pool_len(), 0);
        assert_eq!(pool::children_pool_len(), 0);

        // Inherited-secure owned text (direct child and portal descendant) stays out of TLS pools.
        clear_all();
        drop(col().secure().child(make_owned_text()).portal(POPOVERS, make_owned_text()));
        assert_cold_empty("inherited text");
        assert_eq!(pool::text_spec_pool_len(), 0);
        assert_eq!(pool::exact_str_pool_len(), 0);
        assert_eq!(pool::children_pool_len(), 0);

        // Uniquely-owned `Built` memo subtree inside a secure owner is discarded without pooling.
        let (built, _) = Built::new(col().child(make_labeled()), 1.0, false, None);
        let placeholder = built.placeholder(None);
        drop(built);
        clear_all();
        drop(col().secure().child(placeholder));
        assert_cold_empty("unique memo descendant");

        // Shared portal host (`strong_count > 1`) is neither mutated nor prematurely discarded.
        clear_all();
        let portal_host = row().portal(POPOVERS, make_labeled());
        let kept_host = portal_host.clone();
        drop(col().secure().child(portal_host));
        assert_cold_empty("shared portal host");
        assert_eq!(kept_host.cold.portal.as_deref().map_or(0, |p| p.portals.len()), 1);
        drop(kept_host);

        // Positive control: plain non-secure portal + owned text are recycled normally.
        clear_all();
        drop(row().portal(POPOVERS, make_labeled().child(make_owned_text())));
        assert!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL).0 >= 2);
        assert_eq!(pool::text_spec_pool_len(), 1);
        assert_eq!(pool::exact_str_pool_len(), 1);
        clear_all();
    }

    #[test]
    fn weak_el_cold_slot_is_never_recycled() {
        clear_el_cold_slot_pool();

        let mut s = ElColdSlot::NONE;
        s.get_mut().label = Some(Cow::Borrowed("weak"));
        let weak = Rc::downgrade(s.0.as_ref().unwrap());
        drop(s);
        assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL), (0, 0, 0));
        drop(weak);
        assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL), (0, 0, 0));

        let mut s = ElColdSlot::NONE;
        s.get_mut().label = Some(Cow::Borrowed("cow"));
        let weak = Rc::downgrade(s.0.as_ref().unwrap());
        s.get_mut().help_cut = true;
        assert!(weak.upgrade().is_none());
        assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL), (0, 0, 0));
        drop(weak);
        drop(s);
        assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL).0, 1);
        clear_el_cold_slot_pool();

        let mut s = ElColdSlot::NONE;
        s.get_mut().label = Some(Cow::Borrowed("take"));
        let weak = Rc::downgrade(s.0.as_ref().unwrap());
        let owned = s.into_owned();
        assert_eq!(owned.label.as_deref(), Some("take"));
        assert!(weak.upgrade().is_none());
        assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL), (0, 0, 0));
        drop(weak);
        assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL), (0, 0, 0));
    }

    #[test]
    fn nested_el_cold_drop_does_not_reenter_pool_borrow() {
        clear_el_cold_pool();
        clear_el_cold_slot_pool();

        let mut outer: Cold<ElCold> = Cold::NONE;
        outer.rare.data.push(Arc::new(OnDrop(|| {
            let mut inner: Cold<ElCold> = Cold::NONE;
            inner.label = Some(Cow::Borrowed("inner"));
            drop(inner);
        })));
        drop(outer);
        assert_eq!(cold_rc_pool_stats(&EL_COLD_POOL).0, 2);

        let mut outer_slot = ElColdSlot::NONE;
        outer_slot.get_mut().rare.data.push(Arc::new(OnDrop(|| {
            let mut inner = ElColdSlot::NONE;
            inner.get_mut().label = Some(Cow::Borrowed("inner"));
            drop(inner);
        })));
        drop(outer_slot);
        assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL).0, 2);

        clear_el_cold_pool();
        clear_el_cold_slot_pool();
    }

    #[test]
    fn el_rare_recycles_pointer_resets_fields_skips_secure_and_handles_reentrancy() {
        use crate::el::{col, el};
        clear_el_rare_pool();
        clear_el_cold_pool();
        clear_el_cold_slot_pool();
        clear_shared_transition_slots();

        let addr = {
            let mut r: Cold<ElRare> = Cold::NONE;
            r.motion = Some(Spring::SMOOTH);
            r.role = "button";
            r.animated_changes = true;
            r.unmirrored = true;
            r.help_anchor = Some(String::from("anchor"));
            r.help_cut_rest = 7;
            r.aspect_fit = 1.5;
            r.data.push(Arc::new(42u32));
            std::ptr::from_ref(r.get().unwrap()).addr()
        };
        assert_eq!(cold_rc_pool_stats(&EL_RARE_POOL).0, 1);

        let mut reused: Cold<ElRare> = Cold::NONE;
        let r = &mut *reused;
        assert_eq!(std::ptr::from_ref(r).addr(), addr);
        assert_eq!(r.motion, None);
        assert_eq!(r.role, "group");
        assert!(!r.animated_changes);
        assert!(!r.unmirrored);
        assert_eq!(r.help_anchor, None);
        assert_eq!(r.help_cut_rest, 0);
        assert_eq!(r.aspect_fit, 0.0);
        assert!(r.data.is_empty());
        drop(reused);
        clear_el_rare_pool();

        // Shared `Cold<ElRare>` stays out of the pool until the last owner drops.
        let mut shared: Cold<ElRare> = Cold::NONE;
        shared.animated_changes = true;
        let clone = shared.clone();
        drop(shared);
        assert_eq!(cold_rc_pool_stats(&EL_RARE_POOL).0, 0);
        assert!(clone.animated_changes);
        drop(clone);
        assert_eq!(cold_rc_pool_stats(&EL_RARE_POOL).0, 1);
        clear_el_rare_pool();

        // Nested `Cold<ElRare>` drop during reset runs strictly outside the TLS borrow.
        let mut outer: Cold<ElRare> = Cold::NONE;
        outer.data.push(Arc::new(OnDrop(|| {
            let mut inner: Cold<ElRare> = Cold::NONE;
            inner.animated_changes = true;
            drop(inner);
        })));
        drop(outer);
        assert_eq!(cold_rc_pool_stats(&EL_RARE_POOL).0, 2);
        clear_el_rare_pool();

        // Secure elements and secure subtrees never recycle `ElRare`.
        drop(el().secure().motion(Spring::SMOOTH));
        drop(col().secure().child(el().motion(Spring::SMOOTH)));
        assert_eq!(cold_rc_pool_stats(&EL_RARE_POOL), (0, 0, 0));

        // Clearing shared transition presets on `rest()` must not re-populate `EL_RARE_POOL`
        // regardless of hook registration order.
        let mut warm: Cold<ElRare> = Cold::NONE;
        warm.animated_changes = true;
        drop(warm);
        let mut preset = ElColdSlot::NONE;
        preset.set_transition(Transition::none());
        drop(preset);
        rune_core::rest_hooks::run_thread_rest_hooks();
        assert_eq!(cold_rc_pool_stats(&EL_RARE_POOL), (0, 0, 0));
    }

    #[test]
    fn el_cold_pools_enforce_cap_and_drain_on_hooks() {
        clear_el_cold_pool();
        clear_el_cold_slot_pool();
        clear_el_rare_pool();

        let mut cold_burst: Vec<Cold<ElCold>> = Vec::with_capacity(MAX_EL_COLD_POOL_LEN + 8);
        for _ in 0..(MAX_EL_COLD_POOL_LEN + 8) {
            let mut c: Cold<ElCold> = Cold::NONE;
            c.help_cut = true;
            cold_burst.push(c);
        }
        drop(cold_burst);

        let mut slot_burst: Vec<ElColdSlot> = Vec::with_capacity(MAX_EL_COLD_SLOT_POOL_LEN + 8);
        for _ in 0..(MAX_EL_COLD_SLOT_POOL_LEN + 8) {
            let mut s = ElColdSlot::NONE;
            s.get_mut().help_cut = true;
            slot_burst.push(s);
        }
        drop(slot_burst);

        let mut rare_burst: Vec<Cold<ElRare>> = Vec::with_capacity(MAX_EL_RARE_POOL_LEN + 8);
        for _ in 0..(MAX_EL_RARE_POOL_LEN + 8) {
            let mut r: Cold<ElRare> = Cold::NONE;
            r.animated_changes = true;
            rare_burst.push(r);
        }
        drop(rare_burst);

        let (c_len, c_ret, c_lease) = cold_rc_pool_stats(&EL_COLD_POOL);
        let (s_len, s_ret, s_lease) = cold_rc_pool_stats(&EL_COLD_SLOT_POOL);
        let (r_len, r_ret, r_lease) = cold_rc_pool_stats(&EL_RARE_POOL);
        assert_eq!(c_len, MAX_EL_COLD_POOL_LEN);
        assert_eq!(s_len, MAX_EL_COLD_SLOT_POOL_LEN);
        assert_eq!(r_len, MAX_EL_RARE_POOL_LEN);
        #[cfg(target_pointer_width = "64")]
        {
            assert!(c_ret <= 256 * 1024);
            assert!(s_ret <= 2 * 1024 * 1024);
            assert!(r_ret <= 1024 * 1024);
        }
        if procwatch::gauges_enabled() {
            assert_eq!(c_lease, c_ret);
            assert_eq!(s_lease, s_ret);
            assert_eq!(r_lease, r_ret);
        }

        rune_core::rest_hooks::run_thread_trim_hooks();
        let (c_len, c_ret, c_lease) = cold_rc_pool_stats(&EL_COLD_POOL);
        let (s_len, s_ret, s_lease) = cold_rc_pool_stats(&EL_COLD_SLOT_POOL);
        let (r_len, r_ret, r_lease) = cold_rc_pool_stats(&EL_RARE_POOL);
        assert_eq!(c_len, COLD_POOL_TRIM_KEEP);
        assert_eq!(s_len, COLD_POOL_TRIM_KEEP);
        assert_eq!(r_len, COLD_POOL_TRIM_KEEP);
        if procwatch::gauges_enabled() {
            assert_eq!(c_lease, c_ret);
            assert_eq!(s_lease, s_ret);
            assert_eq!(r_lease, r_ret);
        }

        rune_core::rest_hooks::run_thread_rest_hooks();
        assert_eq!(cold_rc_pool_stats(&EL_COLD_POOL), (0, 0, 0));
        assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL), (0, 0, 0));
        assert_eq!(cold_rc_pool_stats(&EL_RARE_POOL), (0, 0, 0));
    }

    #[test]
    fn shared_transition_presets_reuse_slots_and_drain_on_rest() {
        clear_el_cold_slot_pool();
        clear_shared_transition_slots();

        for preset in [Transition::none(), Transition::identity(), Transition::opacity()] {
            let mut a = ElColdSlot::NONE;
            let mut b = ElColdSlot::NONE;
            a.set_transition(preset);
            b.set_transition(preset);
            assert!(ElColdSlot::cold_ptr_eq(&a, &b));
            assert_eq!(a.transition.as_deref(), Some(&preset));

            // CoW-mutating `ElCold` keeps the shared `ElRare` singleton intact.
            a.get_mut().help_cut = true;
            assert!(!ElColdSlot::cold_ptr_eq(&a, &b));
            assert!(Cold::ptr_eq(&a.rare, &b.rare));
            assert!(!b.help_cut);

            // Setting a preset on an existing `ElCold` with empty `rare` shares `ElRare`.
            let mut c = ElColdSlot::NONE;
            c.get_mut().help_open = true;
            c.set_transition(preset);
            assert!(Cold::ptr_eq(&c.rare, &b.rare));
        }

        // Swapping presets on a bare slot stays on the shared singleton and never populates the pool.
        clear_el_cold_slot_pool();
        let mut s = ElColdSlot::NONE;
        s.set_transition(Transition::none());
        let none_slot = s.clone();
        s.set_transition(Transition::identity());
        assert!(!ElColdSlot::cold_ptr_eq(&s, &none_slot));
        assert_eq!(s.transition.as_deref(), Some(&Transition::identity()));
        drop(none_slot);
        drop(s);

        // Shared singletons never enter `EL_COLD_SLOT_POOL` while cached.
        assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL).0, 0);

        // Signed zero (`-0.0`) must not match canonical `identity` or be skipped on overwrite.
        let neg_zero = Transition::offset(-0.0, 0.0);
        assert_eq!(neg_zero, Transition::identity());
        assert_eq!(ElColdSlot::transition_preset_tag(&neg_zero), 0);
        assert_eq!(ElColdSlot::transition_preset_tag(&Transition::offset(f32::NAN, 0.0)), 0);
        let mut ident = ElColdSlot::NONE;
        ident.set_transition(Transition::identity());
        let mut neg = ElColdSlot::NONE;
        neg.set_transition(neg_zero);
        assert!(!ElColdSlot::cold_ptr_eq(&ident, &neg));
        assert_eq!(neg.transition.as_deref().unwrap().insertion.offset.x.to_bits(), (-0.0f32).to_bits());
        let mut overwrite = ident.clone();
        overwrite.set_transition(neg_zero);
        assert!(!ElColdSlot::cold_ptr_eq(&ident, &overwrite));
        assert_eq!(overwrite.transition.as_deref().unwrap().insertion.offset.x.to_bits(), (-0.0f32).to_bits());
        assert_eq!(ident.transition.as_deref().unwrap().insertion.offset.x.to_bits(), 0.0f32.to_bits());
        overwrite.set_transition(Transition::identity());
        assert_eq!(overwrite.transition.as_deref().unwrap().insertion.offset.x.to_bits(), 0.0f32.to_bits());

        // Overwriting a preset with a custom transition detaches from the shared singleton.
        let mut custom = ElColdSlot::NONE;
        custom.set_transition(Transition::none());
        let shared_none = custom.clone();
        custom.set_transition(Transition::scale(0.9));
        assert!(!ElColdSlot::cold_ptr_eq(&custom, &shared_none));
        assert_eq!(custom.transition.as_deref(), Some(&Transition::scale(0.9)));
        assert_eq!(shared_none.transition.as_deref(), Some(&Transition::none()));

        drop((ident, neg, overwrite, custom, shared_none));
        rune_core::rest_hooks::run_thread_rest_hooks();
        let live_slots = SHARED_TRANSITION_CACHE
            .try_with(|cell| cell.borrow().slots.iter().filter(|s| s.is_some()).count())
            .unwrap();
        assert_eq!(live_slots, 0, "rest hooks must drain shared transition singletons");
    }

    #[test]
    fn shared_instant_motion_presets_reuse_promote_and_drain() {
        clear_el_cold_slot_pool();
        clear_shared_transition_slots();

        assert!(ElColdSlot::anim_eq_instant_bits(&Anim::INSTANT));
        assert!(ElColdSlot::anim_eq_instant_bits(&Anim::from(Spring::NONE)));
        assert!(ElColdSlot::anim_eq_instant_bits(&Anim::from(SpringPair::NONE)));
        let non_instant = [
            Anim::new(Curve::Spring(Spring::NONE)),
            Anim::new(Curve::linear(0.0)),
            Anim { delay: -0.0, ..Anim::INSTANT },
            Anim { delay: f32::NAN, ..Anim::INSTANT },
            Anim { delay: 0.1, ..Anim::INSTANT },
            Anim { blend: Blend::Merge, ..Anim::INSTANT },
            Anim { blend: Blend::Additive, ..Anim::INSTANT },
            Anim { blend: Blend::Proportional, ..Anim::INSTANT },
            Anim { velocity: Velocity::Zero, ..Anim::INSTANT },
            Anim { velocity: Velocity::Uniform(0.0), ..Anim::INSTANT },
            Anim { token: 1, ..Anim::INSTANT },
            Anim { preserve_reduced_easing: true, ..Anim::INSTANT },
            Anim { rest_within: Some(0.0), ..Anim::INSTANT },
            Anim { rest_within: Some(0.5), ..Anim::INSTANT },
            Anim { rest_within: Some(f32::NAN), ..Anim::INSTANT },
        ];
        for cand in non_instant {
            assert!(!ElColdSlot::anim_eq_instant_bits(&cand), "must stay boxed: {cand:?}");
        }

        // Single-axis and combined instant motion reuse identical TLS singletons regardless of order.
        assert_eq!(ElColdSlot::NONE.plain_instant_motion(), Some((false, false)));
        let (mut f1, mut f2) = (ElColdSlot::NONE, ElColdSlot::NONE);
        f1.set_frame_motion(Anim::INSTANT);
        f2.set_frame_motion(Anim::from(Spring::NONE));
        assert!(ElColdSlot::cold_ptr_eq(&f1, &f2));
        assert_eq!(f1.plain_instant_motion(), Some((true, false)));

        let (mut o1, mut o2) = (ElColdSlot::NONE, ElColdSlot::NONE);
        o1.set_opacity_motion(Anim::INSTANT);
        o2.set_opacity_motion(Anim::from(Spring::NONE));
        assert!(ElColdSlot::cold_ptr_eq(&o1, &o2));
        assert_eq!(o1.plain_instant_motion(), Some((false, true)));

        f1.set_opacity_motion(Anim::INSTANT);
        o1.set_frame_motion(Anim::INSTANT);
        assert!(ElColdSlot::cold_ptr_eq(&f1, &o1));
        assert_eq!(f1.plain_instant_motion(), Some((true, true)));
        assert_eq!(f1.frame_motion.as_deref(), Some(&Anim::INSTANT));
        assert_eq!(f1.opacity_motion.as_deref(), Some(&Anim::INSTANT));

        // Combining and swapping transition presets preserves instant motion bits.
        let (mut tf, mut ft) = (ElColdSlot::NONE, ElColdSlot::NONE);
        tf.set_transition(Transition::none());
        tf.set_frame_motion(Anim::INSTANT);
        ft.set_frame_motion(Anim::INSTANT);
        ft.set_transition(Transition::none());
        assert!(ElColdSlot::cold_ptr_eq(&tf, &ft));
        assert_eq!(tf.plain_instant_motion(), None);
        tf.set_transition(Transition::opacity());
        assert_eq!(tf.transition.as_deref(), Some(&Transition::opacity()));
        assert_eq!(tf.frame_motion.as_deref(), Some(&Anim::INSTANT));

        // Existing `ElCold` with empty `rare` shares and promotes `ElRare`.
        let mut with_cold = ElColdSlot::NONE;
        with_cold.get_mut().help_open = true;
        with_cold.set_frame_motion(Anim::INSTANT);
        assert!(Cold::ptr_eq(&with_cold.rare, &f2.rare));
        assert_eq!(with_cold.plain_instant_motion(), None);
        with_cold.set_opacity_motion(Anim::INSTANT);
        assert!(Cold::ptr_eq(&with_cold.rare, &f1.rare));
        assert!(with_cold.help_open);

        // Overwrite `INSTANT -> -0.0 -> custom -> INSTANT` keeps shared singletons immutable.
        let neg = Anim { delay: -0.0, ..Anim::INSTANT };
        let custom = Anim::new(Curve::linear(0.2));
        let mut ov = f2.clone();
        ov.set_frame_motion(neg);
        assert!(!ElColdSlot::cold_ptr_eq(&ov, &f2));
        assert_eq!(ov.frame_motion.as_deref().unwrap().delay.to_bits(), (-0.0f32).to_bits());
        assert_eq!(f2.frame_motion.as_deref().unwrap().delay.to_bits(), 0.0f32.to_bits());
        ov.set_frame_motion(Anim::INSTANT);
        assert_eq!(ov.frame_motion.as_deref().unwrap().delay.to_bits(), 0.0f32.to_bits());
        ov.set_frame_motion(custom);
        assert_eq!(ov.frame_motion.as_deref(), Some(&custom));
        ov.set_frame_motion(Anim::INSTANT);
        assert_eq!(ov.frame_motion.as_deref(), Some(&Anim::INSTANT));
        assert_eq!(cold_rc_pool_stats(&EL_COLD_SLOT_POOL).0, 0);

        // `El::opacity_motion(Anim::INSTANT)` still marks layer isolation.
        drop(crate::el::el().opacity_motion(Anim::INSTANT));
        assert!(rune_core::render_used::layer_isolation_used());

        let count_live = || {
            SHARED_TRANSITION_CACHE
                .try_with(|cell| cell.borrow().slots.iter().filter(|s| s.is_some()).count())
                .unwrap()
        };
        assert!(count_live() > 0);
        drop((f1, f2, o1, o2, tf, ft, with_cold, ov));
        rune_core::rest_hooks::run_thread_trim_hooks();
        assert_eq!(count_live(), 0, "trim hooks must drain shared preset singletons");

        let mut again = ElColdSlot::NONE;
        again.set_opacity_motion(Anim::INSTANT);
        assert_eq!(count_live(), 1);
        drop(again);
        rune_core::rest_hooks::run_thread_rest_hooks();
        assert_eq!(count_live(), 0, "rest hooks must drain shared preset singletons");
    }

    #[test]
    fn el_key_hash_words_matches_cold_bytes_and_zero_pads_inline_tail() {
        assert!(ElColdSlot::NONE.is_none());
        let mut cold = ElColdSlot::NONE;
        cold.trace_name = Some("x");
        assert!(!cold.is_none());

        let full = b"0123456789abcdef";
        for n in 0..=16 {
            let mut padded = [0u8; 16];
            padded[..n].copy_from_slice(&full[..n]);
            let w0 = u64::from_le_bytes(padded[0..8].try_into().unwrap());
            let w1 = u64::from_le_bytes(padded[8..16].try_into().unwrap());
            assert_eq!(hash_key_words(w0, w1, n), hash_key_bytes_cold(&full[..n]), "len={n}");
        }
        assert_ne!(hash_key_bytes_cold(b""), hash_key_bytes_cold(b"\0"));
        assert_ne!(hash_key_bytes_cold(b"\0"), hash_key_bytes_cold(b"\0\0"));

        let mut slot = ElKey::NONE;
        assert!(!slot.is_some());
        assert_eq!(slot.key_hash(), None);
        slot.set_from_memo_key("Z".repeat(EL_KEY_INLINE_CAP).as_str());
        assert!(slot.is_some());
        slot.set_from_memo_key("xy");
        assert_eq!(slot.key_hash(), crate::el::el().key("xy").key.key_hash());
        slot.set_text("Q".repeat(EL_KEY_INLINE_CAP));
        slot.set_text("w".to_owned());
        assert_eq!(slot.key_hash(), crate::el::el().key("w").key.key_hash());
        let rk_long = crate::el::virtual_list::RowKey::new(&"R".repeat(EL_KEY_INLINE_CAP));
        let rk_short = crate::el::virtual_list::RowKey::new("k");
        slot.set_from_row_key(&rk_long);
        slot.set_from_row_key(&rk_short);
        assert_eq!(slot.key_hash(), crate::el::el().key("k").key.key_hash());
        #[cfg(not(debug_assertions))]
        {
            let ElKeyRepr::Inline { len, buf } = &slot.repr else {
                panic!("expected inline key");
            };
            assert_eq!(*len, 1);
            assert!(buf[1..].iter().all(|&b| b == 0), "stale trailing bytes: {buf:?}");
        }
    }
}
