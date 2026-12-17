//! Flatten input sources (`El` and `&El`), child/root placement, and picture/scroll style sizing.

use std::borrow::Cow;

use super::*;

/// An `aspect_fit` element's first layout: it takes the free space along its parent's main axis
/// and the whole cross side, within its max sizes, as the room its fitted box must fit. Its
/// content never sizes the room: with no max along the main axis it starts from 0 and grows.
pub(in crate::runtime) fn fit_room(own: &CompactStyle, parent_row: bool) -> CompactStyle {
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
pub(in crate::runtime) fn fitted(ratio: f32, own: &CompactStyle, room: Size<f32>) -> CompactStyle {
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
pub(in crate::runtime) fn pixel_ratio(pixels: &crate::Pixels) -> f32 {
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
pub(super) fn picture_side(style: &mut CompactStyle) -> Picture {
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
pub(super) enum Picture {
    /// As the style's aspect ratio.
    Styled,
    /// As its leaf's measure (`text_layout::compute_layout`), keyed by the ratio.
    Measured,
}

/// A measured picture's measure key: its ratio, so a new one measures again.
#[inline(always)]
pub(super) fn picture_key(ratio: f32) -> u64 { 0x7069_6300_0000_0000 | u64::from(ratio.to_bits()) }

#[derive(Clone, Copy)]
pub(super) enum ScrollXChild {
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
pub(super) fn apply_scroll_x_child(style: &mut CompactStyle, sx: ScrollXChild) {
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
pub(super) fn merge_path_handlers(
    dst: &mut crate::cold::Cold<crate::el::Handlers>,
    patch: &mut crate::el::PathBind,
) {
    if let Some(next) = patch.on_pointer_move.take() {
        let h: &mut crate::el::Handlers = &mut *dst;
        h.on_pointer_move = Some(match h.on_pointer_move.take() {
            Some(prev) => Rc::new(move |st, p, tx| {
                prev(st, p, tx);
                let prev_live = std::mem::take(&mut tx.live_only);
                let prev_local = prev_live || std::mem::take(&mut tx.local_only);
                next(p, tx);
                let next_local = tx.stays_local();
                tx.live_only &= prev_live;
                tx.local_only = !tx.live_only && prev_local && next_local;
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
                let prev_live = std::mem::take(&mut tx.live_only);
                let prev_local = prev_live || std::mem::take(&mut tx.local_only);
                next(inside, tx);
                let next_local = tx.stays_local();
                tx.live_only &= prev_live;
                tx.local_only = !tx.live_only && prev_local && next_local;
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

pub(super) trait StyleBuf {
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
pub(super) struct ChildEnv {
    pub(super) me: usize,
    pub(super) motion: Spring,
    pub(super) in_row: RowLayout,
    pub(super) row: bool,
    pub(super) sx: Option<ScrollXChild>,
    pub(super) attach_taffy: bool,
}

impl ChildEnv {
    /// Where its child at `index` goes.
    #[inline(always)]
    pub(super) fn place(self, index: usize) -> Place {
        Place { parent: Some(self.me), index, motion: self.motion, in_row: self.in_row, parent_row: self.row, parent_sx: self.sx }
    }
}

/// Where an element flattens to: its parent node, its index among the parent's children, the
/// motion and row layout it inherits, whether its parent lays children out in a row, and the
/// horizontal scroll its parent hands it.
#[derive(Clone, Copy)]
pub(in crate::runtime) struct Place {
    pub(super) parent: Option<usize>,
    pub(super) index: usize,
    pub(super) motion: Spring,
    pub(super) in_row: RowLayout,
    pub(super) parent_row: bool,
    pub(super) parent_sx: Option<ScrollXChild>,
}

impl Place {
    /// Root of a view tree: no parent, index 0, default motion, free row layout, horizontal root.
    #[inline(always)]
    pub(in crate::runtime) fn root() -> Self {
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
    pub(in crate::runtime::commit) fn child(parent: usize, index: usize, motion: Spring, in_row: RowLayout, parent_row: bool) -> Self {
        Self { parent: Some(parent), index, motion, in_row, parent_row, parent_sx: None }
    }
}

/// What a flatten writes: the path scratch, the layout engine, the node list and the memo
/// bookkeeping, with the scale it measures at.
pub(in crate::runtime) struct FlattenTarget<'a, 'm> {
    pub(in crate::runtime) path_buf: &'a mut String,
    pub(in crate::runtime) taffy: &'a mut LayoutEngine,
    pub(in crate::runtime) nodes: &'a mut Vec<Node>,
    pub(in crate::runtime) scale: f32,
    pub(in crate::runtime) memo_ctx: &'a mut memo_reuse::MemoFlattenCtx<'m>,
}

pub(super) struct RefScratch<'a> {
    style: Cow<'a, CompactStyle>,
    vis: Visual,
    text: Option<crate::cold::SharedBox<TextSpec>>,
}

pub(super) struct ColdMeta {
    pub(super) custom_role: Option<&'static str>,
    pub(super) trace_namespace: Option<(&'static str, &'static str)>,
    pub(super) memo: Option<(Rc<str>, u64)>,
    pub(super) window_drag: crate::el::WindowDrag,
    pub(super) ime_purpose: crate::ImePurpose,
    pub(super) motion_overflow: Option<Spring>,
    pub(super) hover_within_overflow: Option<Box<(Anim, Anim)>>,
    pub(super) lang_overflow: Option<crate::text::Language>,
    pub(super) mirror: bool,
    pub(super) mirror_shadows: bool,
    pub(super) pixel_aspect: Option<f32>,
    pub(super) aspect_fit: Option<Box<(f32, CompactStyle)>>,
    pub(super) input: Option<Box<InputSpec>>,
    pub(super) focus: crate::cold::Cold<crate::el::FocusSpec>,
    pub(super) static_scale: f32,
    pub(super) time_scale: f32,
    pub(super) scroll_chrome: Option<Rc<dyn crate::present::ScrollChromeDriver>>,
}

pub(super) type FinishedWork<S, C, K> = (
    types::NodeKey,
    crate::cold::Cold<crate::el::Handlers>,
    Option<crate::cold::SharedBox<TextSpec>>,
    Visual,
    C,
    S,
    K,
);

pub(super) trait FlattenEl: sealed::Sealed {
    type Scratch;
    type Style: StyleBuf;
    type Cold;
    type Children;

    fn as_el(&self) -> &El;
    fn new_scratch(&mut self) -> (Self::Scratch, Option<Box<InputSpec>>);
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
    fn pack_cold(cold: Self::Cold, meta: ColdMeta) -> crate::cold::Cold<NodeCold>;
    fn children_is_empty(children: &Self::Children) -> bool;
    fn recycle_empty_children(children: Self::Children);
    #[cfg(test)]
    fn drive_children(
        exit: Box<NodeExit>,
        children: Self::Children,
        retained: Option<crate::memo::BuiltRc>,
        t: &mut FlattenTarget<'_, '_>,
    ) -> (SlotId, bool);
}

pub(super) struct RetainedSiblingsState {
    pub(super) children: Vec<El>,
    pub(super) idx: usize,
    pub(super) next_range: usize,
    pub(super) built: crate::memo::BuiltRc,
    pub(super) child_inherited: memo_reuse::InheritedFlatten,
    pub(super) child_hover_within: Option<(Anim, Anim)>,
    pub(super) can_reuse_live: bool,
    pub(super) can_reuse_parked: bool,
    pub(super) active_miss: Option<(memo_reuse::SiblingSpanKey, usize, usize, usize)>,
}

pub(super) fn try_begin_retained_siblings(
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
        t.nodes,
        t.memo_ctx.tables,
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
    Ok(RetainedSiblingsState {
        children,
        idx: 0,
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
    #[inline(always)] fn new_scratch(&mut self) -> ((), Option<Box<InputSpec>>) {
        // Only a text field's element has to own its cold fields here; a memo placeholder shares them.
        let input = if self.cold.input.is_some() { take_cold_input(&mut self.cold) } else { None };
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
    #[inline(always)] fn pack_cold(cold: Self::Cold, meta: ColdMeta) -> crate::cold::Cold<NodeCold> { pack_cold_owned(cold, meta) }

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
    #[cfg(test)]
    fn drive_children(
        exit: Box<NodeExit>,
        children: Self::Children,
        retained: Option<crate::memo::BuiltRc>,
        t: &mut FlattenTarget<'_, '_>,
    ) -> (SlotId, bool) {
        iter::drive_owned_node(exit, children, retained, t)
    }
}

impl<'e> FlattenEl for &'e El {
    type Scratch = RefScratch<'e>;
    type Style = Cow<'e, CompactStyle>;
    type Cold = Option<&'e crate::el::ElCold>;
    type Children = &'e El;

    #[inline(always)] fn as_el(&self) -> &El { self }
    #[inline(always)] fn new_scratch(&mut self) -> (RefScratch<'e>, Option<Box<InputSpec>>) {
        let input = self.cold.input.clone();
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
    #[inline(always)] fn pack_cold(cold: Self::Cold, meta: ColdMeta) -> crate::cold::Cold<NodeCold> { pack_cold_ref(cold, meta) }

    #[inline(always)]
    fn children_is_empty(el: &Self::Children) -> bool {
        el.memo_children().is_none_or(|m| m.children.is_empty()) && el.children.is_empty()
    }
    #[inline(always)]
    fn recycle_empty_children(_: Self::Children) {}
    #[cfg(test)]
    fn drive_children(
        exit: Box<NodeExit>,
        el: Self::Children,
        _retained: Option<crate::memo::BuiltRc>,
        t: &mut FlattenTarget<'_, '_>,
    ) -> (SlotId, bool) {
        iter::drive_ref_node(exit, el, t)
    }
}
