//! What keeps `El` at three cache lines: rarely set fields behind `Cold<ElCold>`, booleans packed
//! into `ElFlags`, and the role as a one-byte `RoleTag`. A plain row, column, box or text
//! allocates none of them.

use std::rc::Rc;

use rune_motion::{Anim, Spring, Transition};

use crate::cold::{Cold, Empty};
use crate::el::{A11y, Anchor, FocusSpec, GrowthSpec, ImePurpose, InputSpec, OptionAsAlt, ScrollAxes, ScrollEdges, ScrollSpec, Sticky, WindowDrag};

mod flags;
mod native_view;
#[doc(hidden)] pub use flags::{ElFlags, RoleTag, VirtualFlat};
#[doc(hidden)]
pub use native_view::{AsHostedNativeView, HostedNativeView, HostedNativeViewSlot};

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
    /// `El::ime_option_as_alt` / `El::ime_option_as_alt_mode`.
    #[doc(hidden)] pub option_as_alt: OptionAsAlt,
    /// `El::ime_purpose`.
    #[doc(hidden)] pub ime_purpose: ImePurpose,
    /// `El::window_drag_only` / `El::window_resize` mode, read when `ElFlags` holds the cold drag tag.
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
    #[doc(hidden)] pub virtual_keep_mounted_up_to: usize,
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
}

impl Empty for ElRare {
    const EMPTY: &'static Self = &ElRare {
        looping: None, loop_times: None, transition: None, motion: None,
        ride_bottom: None, role: "group", live: Vec::new(), above: None, above_boundary: None,
        portal: None, span_y_of: None, frame_motion: None, opacity_motion: None, lead: None,
        animated_changes: false, unmirrored: false, lang: None, width_leads: false, instant_entrances: false, mount_whole: false, option_as_alt: OptionAsAlt::None,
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
        *rc = Rc::new(ElColdSlotInner::Cold(c.clone()));
    }
    match Rc::get_mut(rc) {
        Some(ElColdSlotInner::Cold(c)) => c,
        _ => unreachable!("make_cold_mut called on Memo"),
    }
}

/// 8-byte cold + memo slot on [`El`](crate::El).
#[derive(Default)]
#[doc(hidden)] pub struct ElColdSlot(#[doc(hidden)] pub Option<Rc<ElColdSlotInner>>);

impl Clone for ElColdSlot {
    #[inline]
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
            self.0 = Some(Rc::new(ElColdSlotInner::Cold(cold)));
        }
        let rc = self
            .0
            .get_or_insert_with(|| Rc::new(ElColdSlotInner::Cold(ElCold::EMPTY.clone())));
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

    #[doc(hidden)] pub fn into_owned(self) -> ElCold {
        match self.0 {
            None => ElCold::EMPTY.clone(),
            Some(rc) => match Rc::try_unwrap(rc) {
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
enum ElKeyRepr { None, Shared(Rc<str>), Inline { len: u8, buf: [u8; EL_KEY_INLINE_CAP] } }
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
                if s.len() <= EL_KEY_INLINE_CAP { self.set_inline_str(s); } else { self.set_rc(key.into_rc_str()); }
            }
        }
    }

    #[cfg_attr(debug_assertions, track_caller)]
    #[inline]
    fn set_inline_str(&mut self, key: &str) {
        #[cfg(debug_assertions)] { self.inner = crate::runtime::NodeKey::from_str(key); self.source = Some(std::panic::Location::caller()); }
        #[cfg(not(debug_assertions))] { self.repr = el_key_inline_repr(key); }
    }

    /// Sets the shared key text and, in debug builds, records the caller location.
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline]
    #[doc(hidden)] pub fn set_rc(&mut self, key: Rc<str>) {
        #[cfg(debug_assertions)] { self.inner = crate::runtime::NodeKey::from_rc(key); self.source = Some(std::panic::Location::caller()); }
        #[cfg(not(debug_assertions))] { self.repr = ElKeyRepr::Shared(key); }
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
