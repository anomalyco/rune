//! What keeps `El` at three cache lines: rarely set fields behind `Cold<ElCold>`, booleans packed
//! into `ElFlags`, and the role as a one-byte `RoleTag`. A plain row, column, box or text
//! allocates none of them.

use std::rc::Rc;

use rune_motion::{Anim, Spring, Transition};

use crate::cold::{Cold, Empty};
use crate::el::{A11y, Anchor, FocusSpec, GrowthSpec, ImePurpose, InputSpec, OptionAsAlt, ScrollAxes, ScrollEdges, ScrollSpec, Sticky, WindowDrag};

/// Common element cold fields kept inline (`<= 160 B` on 64-bit, matching `NodeCold`) so elements
/// that only set `label`, `help`, `a11y`, `focus`, `input`, `scroll`, `trace_name`,
/// `trace_namespace`, or `memo` avoid allocating the ~750 B [`ElRare`] tail. Rare fields
/// auto-deref through `rare`.
#[derive(Clone)]
pub(crate) struct ElCold {
    pub(crate) rare: Cold<ElRare>,
    pub(crate) focus: Cold<FocusSpec>,
    /// Memo attachment preserved when `cold_mut()` materializes `ElCold` on a memo placeholder.
    pub(crate) memo: Option<crate::memo::BuiltRc>,
    pub(crate) input: Option<Box<InputSpec>>,
    /// `El::level` and `El::expanded`.
    pub(crate) a11y: A11y,
    pub(crate) label: Option<std::borrow::Cow<'static, str>>,
    pub(crate) help: Option<Box<str>>,
    pub(crate) trace_name: Option<&'static str>,
    pub(crate) trace_namespace: Option<(&'static str, &'static str)>,
    pub(crate) time_scale: f32,
    pub(crate) scroll: Option<ScrollSpec>,
    pub(crate) scroll_axes: ScrollAxes,
    /// `El::help_when_truncated`: the tooltip shows only while the text is cut short.
    pub(crate) help_cut: bool,
    /// `El::help_open`: the tooltip shows whatever the pointer does.
    pub(crate) help_open: bool,
    /// `El::help_side`: the side the tooltip shows on; None for under the element.
    pub(crate) help_side: Option<crate::Side>,
    /// `El::selection_enabled`: `Some(false)` turns off selectable texts in this subtree,
    /// `Some(true)` turns them back on under an ancestor's `false`; `None` inherits.
    pub(crate) selection_enabled: Option<bool>,
    /// `El::trailing_space_on_double_click`: `Some(false)` keeps a double-click's word without
    /// trailing spaces or tabs on Windows, `Some(true)` restores the platform rule; `None` inherits.
    pub(crate) trailing_space_on_double_click: Option<bool>,
    /// `El::freeze_while_selected`: `Some(true)` pins selectable read-only text in this subtree
    /// to a snapshot while armed, dragging, or holding a non-empty selection; `None` inherits.
    pub(crate) freeze_while_selected: Option<bool>,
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
pub(crate) enum RowBottom {
    Move { min_top_bits: u32 },
    Stretch,
}

/// Rarely set element fields (overlays, portals, virtualization, live bindings, scroll/help
/// extras, native views, materials, custom data, and debug locations) allocated behind
/// `ElCold::rare` only when populated.
#[derive(Clone)]
pub(crate) struct ElRare {
    pub(crate) looping: Option<Box<rune_motion::LoopSpec>>,
    pub(crate) loop_times: Option<u32>,
    pub(crate) transition: Option<Box<Transition>>,
    pub(crate) motion: Option<Spring>,
    pub(crate) ride_bottom: Option<RowBottom>,
    /// A role outside `RoleTag`'s table, read when the tag is `RoleTag::CUSTOM`.
    pub(crate) role: &'static str,
    pub(crate) live: Vec<crate::live::Bound>,
    pub(crate) above: Option<Anchor>,
    pub(crate) above_boundary: Option<String>,
    pub(crate) portal: Option<Box<crate::el::ElPortalCold>>,
    pub(crate) span_y_of: Option<Rc<str>>,
    pub(crate) frame_motion: Option<Box<Anim>>,
    pub(crate) opacity_motion: Option<Box<Anim>>,
    pub(crate) lead: Option<(Spring, Spring)>,
    /// `El::animated_changes`: an ancestor's `El::instant_changes` stops here.
    pub(crate) animated_changes: bool,
    /// `El::unmirrored`: a right-to-left parent doesn't mirror where it sits.
    pub(crate) unmirrored: bool,
    /// `El::width_leads`: the X axis springs faster when resizing or traveling.
    pub(crate) width_leads: bool,
    /// `El::instant_entrances`: what this subtree gains mounts whole.
    pub(crate) instant_entrances: bool,
    /// `El::ime_option_as_alt` / `El::ime_option_as_alt_mode`.
    pub(crate) option_as_alt: OptionAsAlt,
    /// `El::ime_purpose`.
    pub(crate) ime_purpose: ImePurpose,
    /// `El::window_drag_only` / `El::window_resize` mode, read when `ElFlags` holds the cold drag tag.
    pub(crate) window_drag_cold: WindowDrag,
    pub(crate) transition_motion: Option<Box<(Anim, Anim)>>,
    pub(crate) transition_opacity_motion: Option<Box<(Anim, Anim)>>,
    /// `El::enter_in_instant`: play this element's entrance transition in a `Tx::instant` commit.
    pub(crate) enter_in_instant: bool,
    pub(crate) matched: Option<Rc<str>>,
    pub(crate) matched_motion: Option<Box<Anim>>,
    /// `El::wheel_scrolls`: the viewport a wheel over this element scrolls.
    pub(crate) wheel_scrolls: Option<Box<str>>,
    /// `El::stick_bottom_stop_at`: `(target_key, top_offset)` guard for `stick_bottom`.
    pub(crate) stick_bottom_stop: Option<(Rc<str>, f32)>,
    /// Cold CSS Scroll Snap viewport and/or child configuration (`El::scroll_snap_*`, `scroll_padding*`).
    pub(crate) scroll_snap: Option<Box<crate::el::ScrollSnapSpec>>,
    /// `El::bind_path`: runs during flattening once this element's full tree path is known.
    #[allow(clippy::type_complexity)]
    pub(crate) on_path: Option<Rc<dyn Fn(&str, &mut crate::el::PathBind)>>,
    pub(crate) sticky: Option<Box<Sticky>>,
    pub(crate) scroll_edges: ScrollEdges,
    pub(crate) growth: Option<Box<GrowthSpec>>,
    pub(crate) virtual_estimate: Option<f32>,
    /// Axis of a virtual list (`None` for `.virtualize(..)`, which auto-detects from layout/scroll).
    pub(crate) virtual_axis: Option<crate::el::virtual_list::VirtualAxis>,
    /// 2D wrapped virtual grid configuration (`El::virtual_grid` / `El::virtual_grid_cols`).
    pub(crate) virtual_grid: Option<crate::el::virtual_list::VirtualGridSpec>,
    /// Sorted, deduplicated full-width row entries (`El::virtual_grid_full_rows` /
    /// `El::virtual_grid_sections`).
    pub(crate) virtual_grid_full_rows: Option<Rc<[crate::el::virtual_list::GridFullRow]>>,
    /// Rows `El::virtual_rows` builds at layout time, in place of `children`.
    pub(crate) virtual_rows: Option<Rc<crate::el::virtual_rows::RowSource>>,
    /// [`El::virtual_rows_version`](crate::El::virtual_rows_version), hashed.
    pub(crate) virtual_rows_version: Option<u64>,
    /// [`El::virtual_rows_prefix_version`](crate::El::virtual_rows_prefix_version), hashed.
    pub(crate) virtual_rows_prefix_version: Option<u64>,
    /// [`El::virtual_rows_append_only`](crate::El::virtual_rows_append_only).
    pub(crate) virtual_rows_append_only: bool,
    /// [`El::virtual_selection_skip_eager`](crate::El::virtual_selection_skip_eager).
    pub(crate) virtual_selection_skip_eager: bool,
    /// [`El::virtual_overscan`](crate::El::virtual_overscan), clamped `(overscan, edge)` in viewports.
    pub(crate) virtual_overscan: Option<(f32, f32)>,
    /// [`El::virtual_fill`](crate::El::virtual_fill), offscreen overscan fill policy.
    pub(crate) virtual_fill: crate::el::VirtualFill,
    /// [`El::virtual_row_heights`](crate::El::virtual_row_heights).
    pub(crate) virtual_row_heights: Option<crate::el::virtual_rows::RowHeights>,
    /// [`El::virtual_row_heights_version`](crate::El::virtual_row_heights_version), hashed.
    pub(crate) virtual_row_heights_version: Option<u64>,
    /// [`El::virtual_row_estimates`](crate::El::virtual_row_estimates).
    pub(crate) virtual_row_estimates: Option<crate::el::virtual_rows::RowHeights>,
    /// [`El::virtual_row_estimates_version`](crate::El::virtual_row_estimates_version), hashed.
    pub(crate) virtual_row_estimates_version: Option<u64>,
    /// [`El::virtual_row_set_pos`](crate::El::virtual_row_set_pos).
    pub(crate) virtual_row_set_pos: Option<crate::el::virtual_rows::RowSetPos>,
    /// [`El::virtual_row_labels`](crate::El::virtual_row_labels).
    pub(crate) virtual_row_labels: Option<crate::el::virtual_rows::RowLabels>,
    /// [`El::virtual_sticky_headers`](crate::El::virtual_sticky_headers) / [`El::virtual_sticky_header_levels`](crate::El::virtual_sticky_header_levels), sorted and row-deduplicated `(row_index, depth)` entries.
    pub(crate) virtual_sticky_headers: Option<Rc<[(usize, u8)]>>,
    /// [`El::visible_rows_inset`](crate::El::visible_rows_inset), clamped `(start, end)` occlusion inset in points.
    pub(crate) virtual_visible_inset: Option<(f32, f32)>,
    /// [`El::virtual_items`](crate::El::virtual_items): app-windowed keyed item source.
    pub(crate) virtual_items: Option<Rc<dyn crate::el::items::VirtualItems>>,
    /// [`El::retained`](crate::El::retained): opt-in keyed retained reactive boundary.
    pub(crate) retained: Option<Rc<crate::memo::retained::RetainedSpec>>,
    /// [`El::retained_layer`](crate::El::retained_layer): opt-in independently presented 2D layer.
    pub(crate) retained_layer: Option<Box<crate::present::RetainedLayerSpec>>,
    /// The memo this element was expanded from (`El::expand_memo`) to mount virtual rows.
    pub(crate) expanded_memo: Option<crate::memo::BuiltRc>,
    /// Preserved public `memo` / `region` `(path, version)` identity when `El::expand_memo` runs.
    pub(crate) memo_identity: Option<(Rc<str>, u64)>,
    /// Per-list flattened-slice reuse tag for a `virtual_rows` list inside a kept `region`.
    pub(crate) virtual_flat: VirtualFlat,
    pub(crate) glide: Option<crate::growth::FoldGlide>,
    /// Per-keycap icons for `El::help_keys`, indexed by keycap order across rows.
    pub(crate) help_icons: Vec<(u32, crate::el::HelpKeyIcon)>,
    /// Relative descendant key path whose visible text node gates `help_cut` (`None` = self).
    pub(crate) help_cut_target: Option<String>,
    /// Byte offset inside `help` of trailing rows kept visible when untruncated (`0` = none).
    pub(crate) help_cut_rest: usize,
    /// `El::help_delay`: seconds before the tooltip shows; None for default.
    pub(crate) help_delay: Option<f64>,
    /// `El::help_anchor`: key or key path of the element the tooltip places against.
    pub(crate) help_anchor: Option<String>,
    /// `El::large_content`: iOS Large Content Viewer title and optional icon.
    pub(crate) large_content: Option<Box<crate::el::LargeContentSpec>>,
    pub(crate) material: Option<(crate::SystemMaterial, crate::MaterialParams)>,
    pub(crate) native_view: Option<crate::NativeView>,
    /// `El::aspect_fit`'s width over height; 0 when unset.
    pub(crate) aspect_fit: f32,
    /// Outside disc: logical ascent, descent and line height; resolved with this commit's scale.
    pub(crate) list_disc: Option<[f32; 3]>,
    /// `El::data`: one value per type.
    pub(crate) data: Vec<crate::el::data::ElData>,
    #[cfg(debug_assertions)]
    pub(crate) scroll_source: Option<&'static std::panic::Location<'static>>,
    #[cfg(debug_assertions)]
    pub(crate) virtual_source: Option<&'static std::panic::Location<'static>>,
    #[cfg(debug_assertions)]
    pub(crate) virtual_append_source: Option<&'static std::panic::Location<'static>>,
    #[cfg(debug_assertions)]
    pub(crate) virtual_items_source: Option<&'static std::panic::Location<'static>>,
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
        animated_changes: false, unmirrored: false, width_leads: false, instant_entrances: false, option_as_alt: OptionAsAlt::None,
        ime_purpose: ImePurpose::Normal, window_drag_cold: WindowDrag::None, transition_motion: None,
        transition_opacity_motion: None, enter_in_instant: false, matched: None,
        matched_motion: None, wheel_scrolls: None, stick_bottom_stop: None, scroll_snap: None,
        on_path: None, sticky: None,
        scroll_edges: ScrollEdges {
            fade: 0.0, fade_style: crate::el::FadeStyle::SMOOTH, margin: 0.0,
            anchor: false, no_anchor: false, resize_proportion: false, x_wheel: false,
            drag_auto_scroll: None,
            overscroll_x: crate::el::OverscrollBehavior::Auto,
            overscroll_y: crate::el::OverscrollBehavior::Auto,
            keyboard_dismiss: crate::el::KeyboardDismissMode::None,
            always_bounce: 0,
        },
        growth: None, virtual_estimate: None, virtual_axis: None, virtual_grid: None,
        virtual_grid_full_rows: None,
        virtual_rows: None, virtual_rows_version: None, virtual_rows_prefix_version: None, virtual_rows_append_only: false,
        virtual_selection_skip_eager: false, virtual_overscan: None, virtual_fill: crate::el::VirtualFill::Budgeted, virtual_row_heights: None,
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
pub(crate) enum ElColdSlotInner {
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
pub(crate) struct ElColdSlot(pub(crate) Option<Rc<ElColdSlotInner>>);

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
    pub(crate) const NONE: Self = Self(None);

    #[inline(always)]
    pub(crate) fn get_cold_only(&self) -> Option<&ElCold> {
        match self.0.as_deref()? {
            ElColdSlotInner::Cold(c) => Some(c),
            ElColdSlotInner::Memo(_) => None,
        }
    }

    #[inline(always)]
    pub(crate) fn get(&self) -> Option<&ElCold> {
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
    pub(crate) fn is_empty(&self) -> bool {
        self.get().is_none()
    }

    #[inline(always)]
    pub(crate) fn memo_ref(&self) -> Option<&crate::memo::Built> {
        match self.0.as_deref()? {
            ElColdSlotInner::Memo(b) => Some(b),
            ElColdSlotInner::Cold(c) => c.memo.as_deref(),
        }
    }

    #[inline(always)]
    pub(crate) fn has_memo(&self) -> bool {
        self.memo_ref().is_some()
    }

    #[inline(always)]
    pub(crate) fn memo_clone(&self) -> Option<crate::memo::BuiltRc> {
        let rc = self.0.as_ref()?;
        match rc.as_ref() {
            ElColdSlotInner::Memo(_) => Some(crate::memo::BuiltRc::from_inner(Rc::clone(rc))),
            ElColdSlotInner::Cold(c) => c.memo.clone(),
        }
    }

    #[inline]
    pub(crate) fn set_memo(&mut self, built: crate::memo::BuiltRc) {
        if Self::cold_ptr_eq(self, &built.root.cold) {
            self.0 = Some(built.0);
        } else {
            self.get_mut().memo = Some(built);
        }
    }

    pub(crate) fn take_memo(&mut self) -> Option<crate::memo::BuiltRc> {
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

    pub(crate) fn get_mut(&mut self) -> &mut ElCold {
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
    pub(crate) fn get_mut_if_some(&mut self) -> Option<&mut ElCold> {
        self.get()?;
        Some(self.get_mut())
    }

    #[inline(always)]
    pub(crate) fn rare_get(&self) -> Option<&ElRare> {
        self.get().and_then(|c| c.rare.get())
    }

    #[inline]
    pub(crate) fn rare_get_mut_if_some(&mut self) -> Option<&mut ElRare> {
        self.rare_get()?;
        self.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
    }

    pub(crate) fn into_owned(self) -> ElCold {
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
    pub(crate) fn cold_ptr_eq(a: &Self, b: &Self) -> bool {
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
pub(crate) const EL_KEY_INLINE_CAP: usize = crate::runtime::NodeKey::INLINE_CAP;
#[cfg(all(not(debug_assertions), target_pointer_width = "64"))]
pub(crate) const EL_KEY_INLINE_CAP: usize = 22;
#[cfg(all(not(debug_assertions), not(target_pointer_width = "64")))]
pub(crate) const EL_KEY_INLINE_CAP: usize = 10;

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
pub(crate) struct ElKey {
    #[cfg(debug_assertions)]
    inner: crate::runtime::NodeKey,
    #[cfg(debug_assertions)]
    source: Option<&'static std::panic::Location<'static>>,
    #[cfg(not(debug_assertions))]
    repr: ElKeyRepr,
}

const _: () = assert!(std::mem::size_of::<ElKey>() == std::mem::size_of::<Option<String>>());

impl ElKey {
    #[cfg(test)]
    pub(crate) const INLINE_CAP: usize = EL_KEY_INLINE_CAP;
    #[cfg(debug_assertions)]
    pub(crate) const NONE: Self = Self { inner: crate::runtime::NodeKey::NONE, source: None };
    #[cfg(not(debug_assertions))]
    pub(crate) const NONE: Self = Self { repr: ElKeyRepr::None };

    #[inline(always)]
    pub(crate) fn as_deref(&self) -> Option<&str> {
        #[cfg(debug_assertions)] { self.inner.as_deref() }
        #[cfg(not(debug_assertions))]
        match &self.repr { ElKeyRepr::None => None, ElKeyRepr::Shared(rc) => Some(rc), ElKeyRepr::Inline { len, buf } => Some(el_key_inline_str(*len, buf)) }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn shared_rc(&self) -> Option<Rc<str>> {
        #[cfg(debug_assertions)] { self.inner.shared_rc() }
        #[cfg(not(debug_assertions))]
        match &self.repr { ElKeyRepr::Shared(rc) => Some(Rc::clone(rc)), _ => None }
    }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn is_inline(&self) -> bool {
        #[cfg(debug_assertions)] { self.inner.is_inline() }
        #[cfg(not(debug_assertions))] { matches!(self.repr, ElKeyRepr::Inline { .. }) }
    }

    /// Borrows the key slice only when backed by a heap `Rc<str>` (`None` for `NONE` / inline).
    #[inline(always)]
    pub(crate) fn shared_str(&self) -> Option<&str> {
        #[cfg(debug_assertions)] { self.inner.shared_str() }
        #[cfg(not(debug_assertions))]
        match &self.repr { ElKeyRepr::Shared(rc) => Some(rc), _ => None }
    }

    #[inline]
    pub(crate) fn to_string_opt(&self) -> Option<String> { self.as_deref().map(str::to_owned) }

    /// Moves into a compact [`NodeKey`] for `flatten_owned`, preserving inline and `Rc<str>` keys.
    #[inline]
    pub(crate) fn take_node_key(&mut self) -> crate::runtime::NodeKey {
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
    pub(crate) fn to_node_key(&self) -> crate::runtime::NodeKey {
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
    pub(crate) fn take_rc(&mut self) -> Option<Rc<str>> {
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
    pub(crate) fn set_from_memo_key(&mut self, key: impl crate::memo::IntoMemoKey) {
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
    pub(crate) fn set_rc(&mut self, key: Rc<str>) {
        #[cfg(debug_assertions)] { self.inner = crate::runtime::NodeKey::from_rc(key); self.source = Some(std::panic::Location::caller()); }
        #[cfg(not(debug_assertions))] { self.repr = ElKeyRepr::Shared(key); }
    }

    /// Sets the key text without altering any recorded debug caller location.
    #[inline]
    pub(crate) fn set_text(&mut self, key: String) {
        #[cfg(debug_assertions)] { self.inner = crate::runtime::NodeKey::from_str(&key); }
        #[cfg(not(debug_assertions))]
        { self.repr = if key.len() <= EL_KEY_INLINE_CAP { el_key_inline_repr(&key) } else { ElKeyRepr::Shared(Rc::from(key)) }; }
    }

    /// Replaces the optional shared key text without altering any recorded debug caller location.
    #[inline]
    pub(crate) fn replace_rc(&mut self, key: Option<Rc<str>>) {
        #[cfg(debug_assertions)] { self.inner = key.map_or(crate::runtime::NodeKey::NONE, crate::runtime::NodeKey::from_rc); }
        #[cfg(not(debug_assertions))] { self.repr = key.map_or(ElKeyRepr::None, ElKeyRepr::Shared); }
    }

    #[cfg(debug_assertions)]
    #[inline(always)]
    pub(crate) fn source(&self) -> Option<&'static std::panic::Location<'static>> { self.source }
}

/// Per-list flattened-slice reuse state for a `virtual_rows` list inside a kept `region`.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum VirtualFlat {
    #[default]
    None,
    /// Record this list's flattened node slice under its `RowSource::id`.
    Record(std::num::NonZeroU64),
    /// Reuse the flattened node slice recorded under its `RowSource::id`.
    Reuse(std::num::NonZeroU64),
}

/// An element's booleans and small enums, one bit (or two) each.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ElFlags(u16);

impl ElFlags {
    /// This element or anything under it uses `virtualize` or `virtual_rows`.
    pub(crate) const HAS_VIRTUAL: u16 = 1;
    /// This element or a descendant carries an inline [`El::portal`](crate::El::portal) attachment.
    pub(crate) const HAS_PORTAL: u16 = 1 << 1;
    pub(crate) const ANIMATE_LAYOUT: u16 = 1 << 2;
    pub(crate) const INSTANT_CHANGES: u16 = 1 << 3;
    pub(crate) const VIRTUAL_MOUNT: u16 = 1 << 4;
    pub(crate) const STREAMING: u16 = 1 << 5;
    pub(crate) const WHOLE: u16 = 1 << 6;
    /// `El::ime_cursor`.
    pub(crate) const IME_CURSOR: u16 = 1 << 7;
    pub(crate) const SELECTION_GROUP: u16 = 1 << 8;
    pub(crate) const INERT: u16 = 1 << 9;
    /// The memo placeholder was expanded or given extra children: it shares its cached
    /// children still, but is no longer the cached subtree itself.
    pub(crate) const MEMO_EXTENDED: u16 = 1 << 10;
    const DRAG_SHIFT: u16 = 11;
    const DRAG_MASK: u16 = 0b11 << Self::DRAG_SHIFT;
    /// `El::dir`: none (its parent's), `Ltr`, `Rtl` or `Auto`.
    const DIR_SHIFT: u16 = 13;
    const DIR_MASK: u16 = 0b11 << Self::DIR_SHIFT;
    /// This element or an unexpanded descendant mounts a [`RetainedRegion`](crate::RetainedRegion)
    /// (excluding inline [`El::portal`](crate::El::portal) attachments, which expand when portals relocate).
    pub(crate) const HAS_RETAINED: u16 = 1 << 15;
    const PROPAGATED: u16 = Self::HAS_VIRTUAL | Self::HAS_PORTAL | Self::HAS_RETAINED;

    #[inline(always)]
    pub(crate) fn dir(self) -> Option<crate::Direction> {
        match (self.0 & Self::DIR_MASK) >> Self::DIR_SHIFT {
            1 => Some(crate::Direction::Ltr),
            2 => Some(crate::Direction::Rtl),
            3 => Some(crate::Direction::Auto),
            _ => None,
        }
    }

    #[inline(always)]
    pub(crate) fn set_dir(&mut self, dir: crate::Direction) {
        let bits = match dir {
            crate::Direction::Ltr => 1,
            crate::Direction::Rtl => 2,
            crate::Direction::Auto => 3,
        };
        self.0 = (self.0 & !Self::DIR_MASK) | (bits << Self::DIR_SHIFT);
    }

    #[inline(always)]
    pub(crate) fn has(self, bit: u16) -> bool {
        self.0 & bit != 0
    }

    #[inline(always)]
    pub(crate) fn set(&mut self, bit: u16, on: bool) {
        if on { self.0 |= bit } else { self.0 &= !bit }
    }

    /// Copies bottom-up subtree markers (`HAS_VIRTUAL`, `HAS_PORTAL`, `HAS_RETAINED`) from a child.
    #[inline(always)]
    pub(crate) fn propagate_from(&mut self, child: ElFlags) {
        self.0 |= child.0 & Self::PROPAGATED;
    }

    #[inline(always)]
    pub(crate) fn window_drag_raw(self) -> u16 {
        (self.0 & Self::DRAG_MASK) >> Self::DRAG_SHIFT
    }

    #[inline(always)]
    pub(crate) fn set_window_drag(&mut self, drag: WindowDrag) {
        let bits = match drag {
            WindowDrag::None => 0,
            WindowDrag::Drag => 1,
            WindowDrag::NoDrag => 2,
            WindowDrag::DragOnly | WindowDrag::Resize(_) => 3,
        };
        self.0 = (self.0 & !Self::DRAG_MASK) | (bits << Self::DRAG_SHIFT);
    }
}

/// An element's accessible role as an index into [`crate::a11y::roles::ROLES`];
/// `CUSTOM` reads `ElCold::role`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct RoleTag(u8);

impl RoleTag {
    const fn known(role: &str) -> RoleTag {
        match crate::a11y::roles::index(role) {
            Some(i) => RoleTag(i),
            None => panic!("unknown RoleTag constant"),
        }
    }

    pub(crate) const GROUP: RoleTag = RoleTag::known("group");
    pub(crate) const TEXT: RoleTag = RoleTag::known("text");
    pub(crate) const BUTTON: RoleTag = RoleTag::known("button");
    pub(crate) const ICON: RoleTag = RoleTag::known("icon");
    pub(crate) const IMAGE: RoleTag = RoleTag::known("image");
    pub(crate) const TEXTBOX: RoleTag = RoleTag::known("textbox");
    pub(crate) const SLIDER: RoleTag = RoleTag::known("slider");
    pub(crate) const CUSTOM: RoleTag = RoleTag(u8::MAX);

    /// The tag for `role`, or `None` when it isn't in the canonical role table.
    #[inline]
    pub(crate) const fn of(role: &str) -> Option<RoleTag> {
        match crate::a11y::roles::index(role) {
            Some(i) => Some(RoleTag(i)),
            None => None,
        }
    }

    /// The role's name; `CUSTOM` has none of its own.
    #[inline(always)]
    pub(crate) fn name(self) -> Option<&'static str> {
        crate::a11y::roles::ROLES.get(self.0 as usize).map(|r| r.name)
    }
}

impl crate::El {
    /// The accessible role, as [`role`](crate::El::role) set it.
    #[inline]
    pub(crate) fn role_name(&self) -> &'static str {
        self.role.name().unwrap_or(self.cold.role)
    }

    #[inline]
    pub(crate) fn set_role_name(&mut self, role: &'static str) {
        match RoleTag::of(role) {
            Some(tag) => self.role = tag,
            None => {
                self.role = RoleTag::CUSTOM;
                self.cold_mut().role = role;
            }
        }
    }

    /// What a press on this element does to its window (`window_drag`, `window_drag_only`,
    /// `no_window_drag`, `window_resize`), reading `cold` only when the cold drag tag is set.
    #[inline(always)]
    pub(crate) fn window_drag_mode(&self) -> WindowDrag {
        match self.flags.window_drag_raw() {
            1 => WindowDrag::Drag,
            2 => WindowDrag::NoDrag,
            3 => self.cold.window_drag_cold,
            _ => WindowDrag::None,
        }
    }

    /// The rarely set fields, for writing: the first write allocates them.
    #[inline]
    pub(crate) fn cold_mut(&mut self) -> &mut ElCold {
        &mut self.cold
    }
}
