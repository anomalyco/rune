//! Flatten input sources (`El` and `&El`), child/root placement, and picture/scroll style sizing.

use std::borrow::Cow;

use super::*;

/// An `aspect_fit` element's first layout: it takes the free space along its parent's main axis
/// and the whole cross side, within its max sizes, as the room its fitted box must fit. Its
/// content never sizes the room: with no max along the main axis it starts from 0 and grows.
#[doc(hidden)] pub fn fit_room(own: &CompactStyle, parent_row: bool) -> CompactStyle {
    let zero = |d: LengthPercentageAuto| if d.is_auto() { length(0.0) } else { d };
    let max_size = own.max_size();
    let min_size = own.min_size();
    let main_max = if parent_row { max_size.width } else { max_size.height };
    let size = if parent_row {
        Size { width: main_max.into(), height: auto() }
    } else {
        Size { width: auto(), height: main_max.into() }
    };
    let mut out = own.clone();
    out.set_size(size);
    out.set_min_width(zero(min_size.width));
    out.set_min_height(zero(min_size.height));
    out.set_flex_grow(1.0);
    out.set_flex_shrink(1.0);
    out.set_flex_basis(if main_max.is_auto() { length(0.0) } else { auto() });
    out.set_align_self(Some(AlignSelf::STRETCH));
    out.set_aspect_ratio(None);
    out
}

/// The largest box at `ratio` inside `room`, as the fixed size an `aspect_fit` element lays
/// out at once its room is known.
#[doc(hidden)] pub fn fitted(ratio: f32, own: &CompactStyle, room: Size<f32>) -> CompactStyle {
    let w = room.width.min(room.height * ratio).max(0.0);
    let mut out = own.clone();
    out.set_size(Size { width: length(w), height: length(w / ratio) });
    out.set_flex_grow(0.0);
    out.set_flex_shrink(0.0);
    out.set_flex_basis(auto());
    out.set_aspect_ratio(None);
    out
}

/// Width over height of the image in `pixels`, or 0 while it's empty.
#[doc(hidden)] pub fn pixel_ratio(pixels: &crate::Pixels) -> f32 {
    let (w, h) = pixels.size();
    if w > 0 && h > 0 { w as f32 / h as f32 } else { 0.0 }
}

/// How a picture that takes one side from its image's ratio gets the other. Taffy carries an
/// aspect ratio over from the preferred size before min and max clamp it (`w_full().max_w(176.0)`
/// at 4.4:1 in a 696-point column came out 176 wide yet reserved 158 tall), so a side in points
/// is clamped here first. A percentage under a min or max can't be: that picture measures
/// instead (`Picture::Measured`), its other side from the side it gets, as a browser sizes an
/// image.
#[inline]
#[doc(hidden)] pub fn picture_side(style: &mut CompactStyle) -> Picture {
    let size = style.size();
    let tall = size.height.is_auto();
    let (min, max) = (style.min_size(), style.max_size());
    let (set, min, max) = if tall { (size.width, min.width, max.width) } else { (size.height, min.height, max.height) };
    if min.is_auto() && max.is_auto() { return Picture::Styled; }
    let points = |l: LengthPercentageAuto| l.maybe_resolve(None);
    let limits_in_points = (min.is_auto() || points(min).is_some()) && (max.is_auto() || points(max).is_some());
    let Some(v) = set.maybe_resolve(None).filter(|_| limits_in_points) else { return Picture::Measured };
    let v = points(max).map_or(v, |m| v.min(m));
    let v = points(min).map_or(v, |m| v.max(m));
    let side = Dimension::length(v);
    style.set_size(if tall { Size { width: side, height: size.height } } else { Size { width: size.width, height: side } });
    Picture::Styled
}

/// How a picture's ratio reaches layout.
#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub enum Picture {
    /// As the style's aspect ratio.
    Styled,
    /// As its leaf's measure (`text_layout::compute_layout`), keyed by the ratio.
    Measured,
}

/// A measured picture's measure key: its ratio, so a new one measures again.
#[inline(always)]
#[doc(hidden)] pub fn picture_key(ratio: f32) -> u64 { 0x7069_6300_0000_0000 | u64::from(ratio.to_bits()) }

#[derive(Clone, Copy)]
#[doc(hidden)] pub enum ScrollXChild {
    Single { vertical: bool },
    Many { vertical: bool },
}

/// A horizontal scroll viewport's content without a width of its own, or one filling the
/// viewport (`w_full`), takes its natural one, unwrapped, and at least the viewport's (CSS
/// `width: max-content; min-width: 100%`). Any other width stays as set, narrower than the
/// viewport too. The content never shrinks. The viewport lays it out as a row, where taffy
/// measures a max-content main size unwrapped (a column measures its height wrapped at the
/// viewport's width). With vertical scrolling too it keeps its natural height instead of
/// stretching to the viewport's.
fn unwrapped_width(style: &mut CompactStyle, vertical: bool) {
    let w = style.size().width;
    if w.is_auto() || w == Dimension::percent(1.0) {
        style.set_width(Dimension::max_content());
        if style.flex_basis() == Dimension::ZERO { style.set_flex_basis(auto()); }
        if style.min_size().width.is_auto() { style.set_min_width(percent(1.0)); }
    }
    style.set_flex_shrink(0.0);
    if vertical && style.align_self().is_none() { style.set_align_self(Some(AlignSelf::FLEX_START)); }
}

#[inline]
#[doc(hidden)] pub fn apply_scroll_x_child(style: &mut CompactStyle, sx: ScrollXChild) {
    match sx {
        ScrollXChild::Single { vertical } => unwrapped_width(style, vertical),
        ScrollXChild::Many { vertical } => {
            let w = style.size().width;
            let w_full = w == Dimension::percent(1.0);
            if w.is_auto() || w_full {
                style.set_width(Dimension::max_content());
                if !vertical && style.flex_basis() == Dimension::ZERO {
                    style.set_flex_basis(auto());
                }
                if w_full && style.min_size().width.is_auto() {
                    style.set_min_width(percent(1.0));
                }
            }
            style.set_flex_shrink(0.0);
            if vertical && style.align_self().is_none() {
                style.set_align_self(Some(AlignSelf::FLEX_START));
            }
        }
    }
}

#[cold]
#[inline(never)]
fn take_cold_input(cold: &mut crate::el::ElColdSlot) -> Option<Box<InputSpec>> {
    cold.get_mut_if_some().and_then(|c| c.input.take())
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn merge_path_handlers(
    dst: &mut crate::cold::Cold<crate::el::Handlers>,
    patch: &mut crate::el::PathBind,
) {
    if let Some(next) = patch.on_pointer_move.take() {
        let h: &mut crate::el::Handlers = &mut *dst;
        h.on_pointer_move = Some(match h.on_pointer_move.take() {
            Some(prev) => Rc::new(move |st, p, tx| {
                prev(st, p, tx);
                let flags = crate::el::take_chain_flags(tx);
                next(p, tx);
                crate::el::merge_chain_flags(tx, flags);
            }),
            None => Rc::new(move |_, p, tx| next(p, tx)),
        });
        #[cfg(debug_assertions)]
        if h.sites.pointer_move.is_none() {
            h.sites.pointer_move = patch.pointer_move_site;
        }
    }
    if let Some(next) = patch.on_hover_change.take() {
        let h: &mut crate::el::Handlers = &mut *dst;
        h.on_hover_change = Some(match h.on_hover_change.take() {
            Some(prev) => Rc::new(move |st, inside, tx| {
                prev(st, inside, tx);
                let flags = crate::el::take_chain_flags(tx);
                next(inside, tx);
                crate::el::merge_chain_flags(tx, flags);
            }),
            None => Rc::new(move |_, inside, tx| next(inside, tx)),
        });
        #[cfg(debug_assertions)]
        if h.sites.hover_change.is_none() {
            h.sites.hover_change = patch.hover_change_site;
        }
    }
    if let Some(next) = patch.on_scroll_offset.take() {
        let h: &mut crate::el::Handlers = &mut *dst;
        h.on_scroll_offset = Some(match h.on_scroll_offset.take() {
            Some(prev) => Rc::new(move |at| {
                prev(at);
                next(at);
            }),
            None => next,
        });
    }
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::El {}
    impl Sealed for &super::El {}
}

#[doc(hidden)] pub trait StyleBuf {
    fn as_ref(&self) -> &CompactStyle;
    fn into_owned(self) -> CompactStyle;
}

impl StyleBuf for CompactStyle {
    #[inline(always)] fn as_ref(&self) -> &CompactStyle { self }
    #[inline(always)] fn into_owned(self) -> CompactStyle { self }
}

impl StyleBuf for Cow<'_, CompactStyle> {
    #[inline(always)] fn as_ref(&self) -> &CompactStyle { self }
    #[inline(always)] fn into_owned(self) -> CompactStyle {
        match self { Cow::Borrowed(s) => s.clone(), Cow::Owned(s) => s }
    }
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct ChildEnv {
    #[doc(hidden)] pub me: usize,
    #[doc(hidden)] pub motion: Spring,
    #[doc(hidden)] pub in_row: RowLayout,
    #[doc(hidden)] pub row: bool,
    #[doc(hidden)] pub sx: Option<ScrollXChild>,
    #[doc(hidden)] pub attach_taffy: bool,
}

impl ChildEnv {
    /// Where its child at `index` goes.
    #[inline(always)]
    #[doc(hidden)] pub fn place(self, index: usize) -> Place {
        Place { parent: Some(self.me), index, motion: self.motion, in_row: self.in_row, parent_row: self.row, parent_sx: self.sx }
    }
}

/// Where an element flattens to: its parent node, its index among the parent's children, the
/// motion and row layout it inherits, whether its parent lays children out in a row, and the
/// horizontal scroll its parent hands it.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct Place {
    #[doc(hidden)] pub parent: Option<usize>,
    #[doc(hidden)] pub index: usize,
    #[doc(hidden)] pub motion: Spring,
    #[doc(hidden)] pub in_row: RowLayout,
    #[doc(hidden)] pub parent_row: bool,
    #[doc(hidden)] pub parent_sx: Option<ScrollXChild>,
}

impl Place {
    /// Root of a view tree: no parent, index 0, default motion, free row layout, horizontal root.
    #[inline(always)]
    #[doc(hidden)] pub fn root() -> Self {
        Self {
            parent: None,
            index: 0,
            motion: crate::tok::motion::DEFAULT,
            in_row: RowLayout::Free,
            parent_row: true,
            parent_sx: None,
        }
    }

    /// A child flattened directly under `parent` at `index`, outside a `scroll_x` wrapper.
    #[inline(always)]
    #[doc(hidden)] pub fn child(parent: usize, index: usize, motion: Spring, in_row: RowLayout, parent_row: bool) -> Self {
        Self { parent: Some(parent), index, motion, in_row, parent_row, parent_sx: None }
    }
}

/// Result returned when flattening or reusing a single element subtree finishes.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct DoneNode {
    #[doc(hidden)] pub slot: SlotId,
    #[doc(hidden)] pub dirty: bool,
    #[doc(hidden)] pub count: usize,
    #[doc(hidden)] pub reused: bool,
    #[doc(hidden)] pub contents: bool,
}

/// Active retained-sibling miss range tracked while flattening its direct children.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct ActiveSiblingMiss {
    #[doc(hidden)] pub key: memo_reuse::SiblingSpanKey,
    #[doc(hidden)] pub end_idx: usize,
    #[doc(hidden)] pub child_slots_start: usize,
    #[doc(hidden)] pub node_count_start: usize,
    #[doc(hidden)] pub frozen_before: usize,
}

/// What a flatten writes: the path scratch, the layout engine, the retained node tree, commit
/// delta and undo journal, and the memo bookkeeping, with the scale it measures at.
#[doc(hidden)] pub struct FlattenTarget<'a, 'm> {
    #[doc(hidden)] pub path_buf: &'a mut String,
    #[doc(hidden)] pub taffy: &'a mut LayoutEngine,
    #[doc(hidden)] pub tree: &'a mut types::TreeState,
    #[doc(hidden)] pub delta: &'a mut types::CommitDelta,
    #[doc(hidden)] pub undo: &'a mut types::CommitUndo,
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub memo_ctx: &'a mut memo_reuse::MemoFlattenCtx<'m>,
}

#[doc(hidden)] pub struct RefScratch<'a> {
    style: Cow<'a, CompactStyle>,
    vis: Visual,
    text: Option<crate::cold::SharedBox<TextSpec>>,
}

#[doc(hidden)] pub struct ColdMeta {
    #[doc(hidden)] pub custom_role: Option<&'static str>,
    #[doc(hidden)] pub trace_namespace: Option<(&'static str, &'static str)>,
    #[doc(hidden)] pub text_wrap: Option<crate::text::TextWrap>,
    #[doc(hidden)] pub memo: Option<(Rc<str>, u64)>,
    #[doc(hidden)] pub window_drag: crate::el::WindowDrag,
    #[doc(hidden)] pub ime_purpose: crate::ImePurpose,
    #[doc(hidden)] pub private_input: bool,
    #[doc(hidden)] pub motion_overflow: Option<Spring>,
    #[doc(hidden)] pub hover_within_overflow: Option<Box<(Anim, Anim)>>,
    #[doc(hidden)] pub lang_overflow: Option<crate::text::Language>,
    #[doc(hidden)] pub font_synthesis: crate::text::FontSynthesis,
    #[doc(hidden)] pub calibrate_baseline: bool,
    #[doc(hidden)] pub mirror: bool,
    #[doc(hidden)] pub mirror_shadows: bool,
    #[doc(hidden)] pub pixel_aspect: Option<f32>,
    #[doc(hidden)] pub aspect_fit: Option<Box<(f32, CompactStyle)>>,
    #[doc(hidden)] pub input: Option<Box<InputSpec>>,
    #[doc(hidden)] pub focus: crate::cold::Cold<crate::el::FocusSpec>,
    #[doc(hidden)] pub static_scale: f32,
    #[doc(hidden)] pub time_scale: f32,
    #[doc(hidden)] pub scroll_chrome: Option<Rc<dyn crate::present::ScrollChromeDriver>>,
}

#[doc(hidden)] pub type FinishedWork<S, C, K> = (
    types::NodeKey,
    crate::cold::Cold<crate::el::Handlers>,
    Option<crate::cold::SharedBox<TextSpec>>,
    Visual,
    C,
    S,
    K,
);

#[doc(hidden)] pub trait FlattenEl: sealed::Sealed {
    type Scratch;
    type Style: StyleBuf;
    type Cold;
    type Children;

    fn as_el(&self) -> &El;
    fn new_scratch(&mut self, in_secure: bool) -> (Self::Scratch, Option<Box<InputSpec>>);
    fn style<'a>(&'a self, s: &'a Self::Scratch) -> &'a CompactStyle;
    fn style_mut<'a>(&'a mut self, s: &'a mut Self::Scratch) -> &'a mut CompactStyle;
    fn replace_style(&mut self, s: &mut Self::Scratch, style: CompactStyle) -> CompactStyle;
    fn vis<'a>(&'a self, s: &'a Self::Scratch) -> &'a Visual;
    fn vis_mut<'a>(&'a mut self, s: &'a mut Self::Scratch) -> &'a mut Visual;
    fn text_mut<'a>(&'a mut self, s: &'a mut Self::Scratch) -> &'a mut Option<crate::cold::SharedBox<TextSpec>>;
    fn text_and_vis_mut<'a>(&'a mut self, s: &'a mut Self::Scratch) -> (&'a mut Option<crate::cold::SharedBox<TextSpec>>, &'a mut Visual);
    fn style_mut_and_vis<'a>(&'a mut self, s: &'a mut Self::Scratch) -> (&'a mut CompactStyle, &'a Visual);
    fn finish(self, s: Self::Scratch) -> FinishedWork<Self::Style, Self::Cold, Self::Children>;
    fn cold_is_empty(cold: &Self::Cold) -> bool;
    fn pack_cold(cold: Self::Cold, meta: ColdMeta, allow_recycle: bool) -> crate::cold::Cold<NodeCold>;
    fn children_is_empty(children: &Self::Children) -> bool;
    fn recycle_empty_children(children: Self::Children);
    #[cfg(any(test, feature = "test-helpers"))]
    fn drive_children(
        exit: NodeExit,
        memo_record: Option<MemoRecord>,
        children: Self::Children,
        retained: Option<crate::memo::BuiltRc>,
        t: &mut FlattenTarget<'_, '_>,
    ) -> (SlotId, bool);
}

#[doc(hidden)] pub struct RetainedSiblingsState {
    #[doc(hidden)] pub children: std::collections::VecDeque<El>,
    #[doc(hidden)] pub idx: usize,
    #[doc(hidden)] pub total: usize,
    #[doc(hidden)] pub next_range: usize,
    #[doc(hidden)] pub built: crate::memo::BuiltRc,
    #[doc(hidden)] pub child_inherited: memo_reuse::InheritedFlatten,
    #[doc(hidden)] pub child_hover_within: Option<(Anim, Anim)>,
    #[doc(hidden)] pub can_reuse_live: bool,
    #[doc(hidden)] pub can_reuse_parked: bool,
    #[doc(hidden)] pub active_miss: Option<ActiveSiblingMiss>,
}

#[doc(hidden)] pub fn try_begin_retained_siblings(
    children: Vec<El>,
    env: ChildEnv,
    t: &FlattenTarget<'_, '_>,
    built: crate::memo::BuiltRc,
) -> Result<RetainedSiblingsState, Vec<El>> {
    let Some(plan) = built.retained_siblings.as_deref() else {
        return Err(children);
    };
    if children.len() != built.children.children.len() {
        return Err(children);
    }
    let Some(reg) = t.memo_ctx.retained else {
        return Err(children);
    };
    if reg.is_staged_duplicate(plan.retained_id) {
        return Err(children);
    }
    let (child_inherited, child_hover_within) = memo_reuse::inherited_for(
        Some(env.me),
        t.tree.slots_slice(),
        &t.tree.tables,
        env.motion,
        env.in_row,
        t.scale,
        t.memo_ctx.foreground,
    );
    if child_inherited.in_secure {
        return Err(children);
    }
    let r_idx = plan.retained_idx as usize;
    let Some(r_key) = children.get(r_idx).and_then(|c| c.key.as_deref()) else {
        return Err(children);
    };
    let retained_path = node_path(t.path_buf, Some(r_key), r_idx);
    if reg.has_staged_under(&retained_path) {
        return Err(children);
    }
    let frozen_clear = t.memo_ctx.frozen_texts.is_none_or(|m| m.is_empty());
    let same_live_path = reg.is_staged_same_path(plan.retained_id, &retained_path);
    let can_reuse_live = same_live_path && t.memo_ctx.committed_siblings.is_some() && frozen_clear;
    let can_reuse_parked = !same_live_path
        && reg.is_staged_at_path(plan.retained_id, &retained_path)
        && t.memo_ctx.parked.is_some()
        && frozen_clear;
    let total = children.len();
    Ok(RetainedSiblingsState {
        children: std::collections::VecDeque::from(children),
        idx: 0,
        total,
        next_range: 0,
        built,
        child_inherited,
        child_hover_within,
        can_reuse_live,
        can_reuse_parked,
        active_miss: None,
    })
}

impl FlattenEl for El {
    type Scratch = ();
    type Style = CompactStyle;
    type Cold = crate::el::ElColdSlot;
    type Children = (Option<crate::memo::BuiltRc>, Vec<El>);

    #[inline(always)] fn as_el(&self) -> &El { self }
    #[inline(always)] fn new_scratch(&mut self, in_secure: bool) -> ((), Option<Box<InputSpec>>) {
        // Only a text field's element has to own its cold fields here; a memo placeholder shares them.
        let mut input = if self.cold.input.is_some() { take_cold_input(&mut self.cold) } else { None };
        if in_secure && let Some(inp) = input.as_deref_mut() {
            inp.secure = true;
            inp.detach_edit();
        }
        ((), input)
    }
    #[inline(always)] fn style<'a>(&'a self, _: &'a ()) -> &'a CompactStyle { &self.style }
    #[inline(always)] fn style_mut<'a>(&'a mut self, _: &'a mut ()) -> &'a mut CompactStyle { &mut self.style }
    #[inline(always)] fn replace_style(&mut self, _: &mut (), style: CompactStyle) -> CompactStyle { std::mem::replace(&mut self.style, style) }
    #[inline(always)] fn vis<'a>(&'a self, _: &'a ()) -> &'a Visual { &self.vis }
    #[inline(always)] fn vis_mut<'a>(&'a mut self, _: &'a mut ()) -> &'a mut Visual { &mut self.vis }
    #[inline(always)] fn text_mut<'a>(&'a mut self, _: &'a mut ()) -> &'a mut Option<crate::cold::SharedBox<TextSpec>> { &mut self.text }
    #[inline(always)] fn text_and_vis_mut<'a>(&'a mut self, _: &'a mut ()) -> (&'a mut Option<crate::cold::SharedBox<TextSpec>>, &'a mut Visual) { (&mut self.text, &mut self.vis) }
    #[inline(always)] fn style_mut_and_vis<'a>(&'a mut self, _: &'a mut ()) -> (&'a mut CompactStyle, &'a Visual) { (&mut self.style, &self.vis) }
    #[inline(always)] fn finish(mut self, _: ()) -> FinishedWork<Self::Style, Self::Cold, Self::Children> {
        let key = self.key.take_node_key();
        let handlers = std::mem::take(&mut self.handlers);
        let text = self.text.take();
        let vis = std::mem::take(&mut self.vis);
        let mut cold = std::mem::take(&mut self.cold);
        let style = std::mem::take(&mut self.style);
        let children = std::mem::take(&mut self.children);
        let memo = cold.take_memo();
        (key, handlers, text, vis, cold, style, (memo, children))
    }
    #[inline(always)] fn cold_is_empty(cold: &Self::Cold) -> bool { cold.is_empty() }
    #[inline(always)] fn pack_cold(cold: Self::Cold, meta: ColdMeta, allow_recycle: bool) -> crate::cold::Cold<NodeCold> { pack_cold_owned_with(cold, meta, allow_recycle) }

    #[inline(always)]
    fn children_is_empty((memo, children): &Self::Children) -> bool {
        memo.as_ref().is_none_or(|b| b.children.children.is_empty()) && children.is_empty()
    }
    #[inline(always)]
    fn recycle_empty_children((_, children): Self::Children) {
        if children.capacity() > 0 {
            crate::el::pool::recycle_children(children);
        }
    }
    #[cfg(any(test, feature = "test-helpers"))]
    fn drive_children(
        exit: NodeExit,
        memo_record: Option<MemoRecord>,
        children: Self::Children,
        retained: Option<crate::memo::BuiltRc>,
        t: &mut FlattenTarget<'_, '_>,
    ) -> (SlotId, bool) {
        iter::drive_owned_node(exit, memo_record, children, retained, t)
    }
}

impl<'e> FlattenEl for &'e El {
    type Scratch = RefScratch<'e>;
    type Style = Cow<'e, CompactStyle>;
    type Cold = Option<&'e crate::el::ElCold>;
    type Children = &'e El;

    #[inline(always)] fn as_el(&self) -> &El { self }
    #[inline(always)] fn new_scratch(&mut self, in_secure: bool) -> (RefScratch<'e>, Option<Box<InputSpec>>) {
        // Share the detached `TextEdit` snapshot for non-secure inputs so `edit.text`'s address,
        // certified hash, and paragraph edit hint survive borrowed `memo`/`region` flattening.
        let input = self.cold.input.as_deref().map(|inp| Box::new(inp.clone_for_flatten(in_secure)));
        (RefScratch { style: Cow::Borrowed(&self.style), vis: self.vis.clone(), text: self.text.clone() }, input)
    }
    #[inline(always)] fn style<'a>(&'a self, s: &'a RefScratch<'e>) -> &'a CompactStyle { &s.style }
    #[inline(always)] fn style_mut<'a>(&'a mut self, s: &'a mut RefScratch<'e>) -> &'a mut CompactStyle { s.style.to_mut() }
    #[inline(always)] fn replace_style(&mut self, s: &mut RefScratch<'e>, style: CompactStyle) -> CompactStyle {
        std::mem::replace(&mut s.style, Cow::Owned(style)).into_owned()
    }
    #[inline(always)] fn vis<'a>(&'a self, s: &'a RefScratch<'e>) -> &'a Visual { &s.vis }
    #[inline(always)] fn vis_mut<'a>(&'a mut self, s: &'a mut RefScratch<'e>) -> &'a mut Visual { &mut s.vis }
    #[inline(always)] fn text_mut<'a>(&'a mut self, s: &'a mut RefScratch<'e>) -> &'a mut Option<crate::cold::SharedBox<TextSpec>> { &mut s.text }
    #[inline(always)] fn text_and_vis_mut<'a>(&'a mut self, s: &'a mut RefScratch<'e>) -> (&'a mut Option<crate::cold::SharedBox<TextSpec>>, &'a mut Visual) { (&mut s.text, &mut s.vis) }
    #[inline(always)] fn style_mut_and_vis<'a>(&'a mut self, s: &'a mut RefScratch<'e>) -> (&'a mut CompactStyle, &'a Visual) { (s.style.to_mut(), &s.vis) }
    #[inline(always)] fn finish(self, s: RefScratch<'e>) -> FinishedWork<Self::Style, Self::Cold, Self::Children> {
        (self.key.to_node_key(), self.handlers.clone(), s.text, s.vis, self.cold.get(), s.style, self)
    }
    #[inline(always)] fn cold_is_empty(cold: &Self::Cold) -> bool { cold.is_none() }
    #[inline(always)] fn pack_cold(cold: Self::Cold, meta: ColdMeta, _allow_recycle: bool) -> crate::cold::Cold<NodeCold> { pack_cold_ref(cold, meta) }

    #[inline(always)]
    fn children_is_empty(el: &Self::Children) -> bool {
        el.memo_children().is_none_or(|m| m.children.is_empty()) && el.children.is_empty()
    }
    #[inline(always)]
    fn recycle_empty_children(_: Self::Children) {}
    #[cfg(any(test, feature = "test-helpers"))]
    fn drive_children(
        exit: NodeExit,
        memo_record: Option<MemoRecord>,
        el: Self::Children,
        _retained: Option<crate::memo::BuiltRc>,
        t: &mut FlattenTarget<'_, '_>,
    ) -> (SlotId, bool) {
        iter::drive_ref_node(exit, memo_record, el, t)
    }
}
