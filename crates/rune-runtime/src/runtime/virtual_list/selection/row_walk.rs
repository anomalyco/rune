//! Collects selectable texts and `selection_copy` providers from built virtual rows,
//! expanding nested `RowSource` lists on demand when walking an unmounted outer row.

use rune_layout::prelude::{CompactLength, Display, FlexDirection};

use super::{MAX_VIRTUAL_COPY_ROWS, OffscreenText, Pins};
use crate::el::{ClipAxes, El, SelectionCopy, TextSpec};

/// True when a Taffy dimension or max-size is a definite non-positive length/percent (`<= 0`).
#[inline]
fn is_zero_dim(raw: CompactLength) -> bool {
    matches!(raw.tag(), CompactLength::LENGTH_TAG | CompactLength::PERCENT_TAG) && raw.value() <= 0.0
}

/// True when a Taffy min-size is a definite strictly positive length (`> 0`).
#[inline]
fn is_positive_length(raw: CompactLength) -> bool {
    raw.tag() == CompactLength::LENGTH_TAG && raw.value() > 0.0
}

/// True when `el`'s static or live-bound size along `vertical` is collapsed to `<= 0.0`,
/// following CSS/Taffy precedence: `min` overrides `max`, `max` clamps base/live size, and a
/// zero `WidthFrac`/`HeightFrac` post-layout paint scale collapses the presented box.
fn axis_collapsed(el: &El, vertical: bool) -> bool {
    let (dim, min_dim, max_dim, live_prop, frac_prop) = if vertical {
        (
            el.style.size().height.into_raw(),
            el.style.min_size().height.into_raw(),
            el.style.max_size().height.into_raw(),
            crate::live::Property::Height,
            crate::live::Property::HeightFrac,
        )
    } else {
        (
            el.style.size().width.into_raw(),
            el.style.min_size().width.into_raw(),
            el.style.max_size().width.into_raw(),
            crate::live::Property::Width,
            crate::live::Property::WidthFrac,
        )
    };
    let mut live_dim: Option<f32> = None;
    for b in &el.cold.live {
        if b.property == frac_prop && b.peek_f32().is_some_and(|v| v <= 0.0) {
            return true;
        }
        if b.property == live_prop {
            live_dim = b.peek_f32().and_then(crate::runtime::commit::live_size::sanitize_live_size);
        }
    }
    if is_positive_length(min_dim) {
        return false;
    }
    if is_zero_dim(max_dim) {
        return true;
    }
    if let Some(v) = live_dim {
        return v <= 0.0;
    }
    is_zero_dim(dim)
}

/// True when `el` is hidden as a subtree (matching mounted `is_text_hidden` for ancestors):
/// `display: none`, zero opacity/scale/singular affine, or a clipping container collapsed to zero
/// along a clipped axis.
fn is_offscreen_subtree_hidden(el: &El) -> bool {
    if el.style.is_hidden()
        || el.vis.opacity <= 0.001
        || el.vis.cold.get().is_some_and(|c| c.layer_opacity <= 0.001)
        || el.scale.abs() <= 1e-6
        || el.vis.cold.get().and_then(|c| c.affine.as_deref()).is_some_and(crate::el::SubtreeTransform::is_singular)
        || el.cold.live.iter().any(|b| match b.property {
            crate::live::Property::Opacity => b.peek_f32().is_some_and(|v| v <= 0.001),
            crate::live::Property::Scale => b.peek_f32().is_some_and(|v| v.abs() <= 1e-6),
            _ => false,
        })
    {
        return true;
    }
    let clip_axes = if el.vis.cold.get().is_some_and(|c| c.clip_radius.is_some()) || el.cold.scroll.is_some() {
        Some(ClipAxes::Both)
    } else {
        el.vis.cold.get().and_then(|c| c.clip.map(|_| c.clip_axes))
    };
    clip_axes.is_some_and(|axes| (axes.x() && axis_collapsed(el, false)) || (axes.y() && axis_collapsed(el, true)))
}

/// True when a leaf selectable text element `el` clips itself out of sight (matching mounted
/// `visibility.rs` `self_clips`, while keeping auto-width empty `.truncate()` / `.truncate_fade()`
/// text rows selectable when height is positive).
fn is_offscreen_self_clipped(el: &El, spec: &TextSpec) -> bool {
    let has_clip_radius = el.vis.cold.get().is_some_and(|c| c.clip_radius.is_some());
    let self_clips = has_clip_radius || spec.truncate || spec.truncate_fade;
    if !self_clips {
        return false;
    }
    if axis_collapsed(el, true) {
        return true;
    }
    if axis_collapsed(el, false) {
        return has_clip_radius || !spec.content_str().is_empty();
    }
    false
}

struct NestedWalk<'s> {
    state: crate::states::StatesRef<'s>,
    remaining_rows: usize,
    built_rows: usize,
    truncated: bool,
}

/// Collects selectable texts and `selection_copy` providers from an offscreen row `row_el`.
#[cfg(any(test, feature = "test-helpers"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn collect_virtual_row_selection(
    row_el: &El,
    list_path: &str,
    row_key: &str,
    row_index: usize,
    list_group: Option<&str>,
    list_inert: bool,
    list_selection_off: bool,
    texts: &mut Vec<OffscreenText>,
    copy_providers: &mut Vec<(String, SelectionCopy)>,
) {
    let mut order_in_row = 0usize;
    let row_path = crate::runtime::flatten::node_path(list_path, Some(row_key), 0);
    walk_row_el(
        row_el, list_path, row_key, row_index, &row_path, "",
        list_group, list_inert, list_selection_off, false, &mut order_in_row, texts, copy_providers, None,
    );
}

/// Collects selectable texts and `selection_copy` providers from an offscreen row `row_el`,
/// expanding any nested `El::virtual_rows` `RowSource` inside it on demand using `state` up to
/// `max_nested_rows`. Returns `(nested_rows_built, truncated)`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn collect_virtual_row_selection_with_state(
    row_el: &El,
    list_path: &str,
    row_key: &str,
    row_index: usize,
    list_group: Option<&str>,
    list_inert: bool,
    list_selection_off: bool,
    list_in_secure: bool,
    state: crate::states::StatesRef<'_>,
    max_nested_rows: usize,
    texts: &mut Vec<OffscreenText>,
    copy_providers: &mut Vec<(String, SelectionCopy)>,
) -> (usize, bool) {
    let mut order_in_row = 0usize;
    let row_path = crate::runtime::flatten::node_path(list_path, Some(row_key), 0);
    let mut nested = NestedWalk {
        state,
        remaining_rows: max_nested_rows,
        built_rows: 0,
        truncated: false,
    };
    walk_row_el(
        row_el, list_path, row_key, row_index, &row_path, "",
        list_group, list_inert, list_selection_off, list_in_secure, &mut order_in_row, texts, copy_providers,
        Some(&mut nested),
    );
    (nested.built_rows, nested.truncated)
}

/// Collects one built row's selectable texts into `pins`. A row builder that panics before this
/// leaves everything collected before it in the state, as dev wrote straight into its list did.
#[cfg(any(test, feature = "test-helpers"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn collect_row_into_pins(
    pins: &mut Pins,
    row_el: &El,
    list_path: &str,
    row_key: &str,
    row_index: usize,
    list_group: Option<&str>,
    list_inert: bool,
    list_selection_off: bool,
) {
    if let Some((texts, providers)) = pins.text_buffers() {
        collect_virtual_row_selection(
            row_el, list_path, row_key, row_index, list_group, list_inert, list_selection_off, texts, providers,
        );
    }
}

/// Like [`collect_row_into_pins`], also expanding nested `El::virtual_rows` sources on demand
/// using `state` (bounded by [`MAX_VIRTUAL_COPY_ROWS`]).
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn collect_row_into_pins_with_state(
    pins: &mut Pins,
    row_el: &El,
    list_path: &str,
    row_key: &str,
    row_index: usize,
    list_group: Option<&str>,
    list_inert: bool,
    list_selection_off: bool,
    list_in_secure: bool,
    state: crate::states::StatesRef<'_>,
) {
    if let Some((texts, providers)) = pins.text_buffers() {
        let _ = collect_virtual_row_selection_with_state(
            row_el, list_path, row_key, row_index, list_group, list_inert, list_selection_off,
            list_in_secure, state, MAX_VIRTUAL_COPY_ROWS, texts, providers,
        );
    }
}

enum RowNode<'a> {
    Borrowed(&'a El),
    Owned(Box<El>),
}

impl RowNode<'_> {
    #[inline]
    fn as_el(&self) -> &El {
        match self {
            Self::Borrowed(el) => el,
            Self::Owned(el) => el,
        }
    }
}

enum RowChildren<'a> {
    /// Regular children stored in reverse order so `pop` visits them in pre-order.
    Els(Vec<(usize, RowNode<'a>)>),
    /// Lazy nested `virtual_rows` expansion, keeping the owning `El` alive for `virtual_rows`.
    Virtual {
        owner: RowNode<'a>,
        keys: Vec<crate::el::virtual_list::RowKey>,
        next: usize,
    },
}

struct RowFrame<'a> {
    path: String,
    rel_path: String,
    group: Option<std::rc::Rc<str>>,
    inert: bool,
    selection_off: bool,
    in_secure: bool,
    is_row: bool,
    had_child_text: bool,
    pending_before_len: Option<usize>,
    children: RowChildren<'a>,
}

struct RowEnter<'a> {
    node: RowNode<'a>,
    path: String,
    rel_path: String,
    parent_group: Option<std::rc::Rc<str>>,
    parent_inert: bool,
    parent_selection_off: bool,
    parent_in_secure: bool,
}

#[allow(clippy::too_many_arguments)]
fn walk_row_el(
    root: &El,
    list_path: &str,
    row_key: &str,
    row_index: usize,
    path: &str,
    rel_path: &str,
    parent_group: Option<&str>,
    parent_inert: bool,
    parent_selection_off: bool,
    parent_in_secure: bool,
    order_in_row: &mut usize,
    texts: &mut Vec<OffscreenText>,
    copy_providers: &mut Vec<(String, SelectionCopy)>,
    mut nested: Option<&mut NestedWalk<'_>>,
) {
    use std::rc::Rc;

    let mut frames: Vec<RowFrame<'_>> = Vec::new();
    let mut pending = Some(RowEnter {
        node: RowNode::Borrowed(root),
        path: path.to_owned(),
        rel_path: rel_path.to_owned(),
        parent_group: parent_group.map(Rc::from),
        parent_inert,
        parent_selection_off,
        parent_in_secure,
    });

    loop {
        if let Some(enter) = pending.take() {
            let RowEnter {
                node,
                path,
                rel_path,
                parent_group,
                parent_inert,
                parent_selection_off,
                parent_in_secure,
            } = enter;
            let el = node.as_el();
            if is_offscreen_subtree_hidden(el) {
                continue;
            }
            let inert = parent_inert || el.flags.has(crate::el::ElFlags::INERT);
            let selection_off =
                crate::el::selection_off(el.cold.selection_enabled, parent_selection_off);
            let in_secure = parent_in_secure
                || el.cold.get().is_some_and(|c| {
                    c.a11y.secure || c.input.as_deref().is_some_and(|i| i.edit.is_secure())
                })
                || el.text.as_deref().is_some_and(|t| t.redacted);
            let group = if el.flags.has(crate::el::ElFlags::SELECTION_GROUP) {
                Some(Rc::from(path.as_str()))
            } else {
                parent_group
            };
            if !inert && let Some(f) = el.handlers.get().and_then(|h| h.selection_copy.as_ref()) {
                copy_providers.push((path.clone(), f.clone()));
            }
            let is_row = el.style.display() == Display::Flex
                && matches!(
                    el.style.flex_direction(),
                    FlexDirection::Row | FlexDirection::RowReverse
                );
            let mut had_child_text = false;
            if !inert && !selection_off && !in_secure && let Some(t) = &el.text {
                let demoted = el.cold.input.as_deref().filter(|inp| {
                    crate::runtime::flatten::demote_input::should_demote_input(inp, t, in_secure)
                });
                let eligible =
                    demoted.is_some() || (el.cold.input.is_none() && t.selectable && !t.redacted);
                if eligible {
                    let mut spec = TextSpec::clone(t);
                    if let Some(inp) = demoted {
                        crate::runtime::flatten::demote_input::demote_text_spec(
                            inp,
                            &mut spec,
                            el.handlers.cursor.is_none(),
                        );
                    }
                    if !is_offscreen_self_clipped(el, &spec) {
                        if spec.positioned().is_none() {
                            spec.apply_isolates();
                            spec.apply_case();
                        }
                        texts.push(OffscreenText {
                            list_path: list_path.to_owned(),
                            row_key: row_key.to_owned(),
                            row_index,
                            order_in_row: *order_in_row,
                            rel_path: rel_path.clone(),
                            path: path.clone(),
                            key: el.key.to_string_opt(),
                            group_path: group.as_deref().map(str::to_owned),
                            spec,
                            tab_before: false,
                        });
                        *order_in_row += 1;
                        had_child_text = true;
                    }
                }
            }
            let virtual_keys = if el.children.is_empty()
                && let Some(inner_rows) = el.cold.virtual_rows.as_ref()
                && let Some(nw) = nested.as_deref_mut()
            {
                let take = inner_rows.count.min(nw.remaining_rows);
                if take < inner_rows.count {
                    nw.truncated = true;
                }
                Some(inner_rows.collect_keys_range(nw.state, 0..take))
            } else {
                None
            };
            let children = if let Some(keys) = virtual_keys {
                if keys.is_empty() {
                    continue;
                }
                RowChildren::Virtual { owner: node, keys, next: 0 }
            } else {
                let mut kids: Vec<(usize, RowNode<'_>)> = match node {
                    RowNode::Borrowed(el) => el
                        .all_children()
                        .enumerate()
                        .map(|(i, c)| (i, RowNode::Borrowed(c)))
                        .collect(),
                    RowNode::Owned(mut el) => {
                        el.expand_memo();
                        std::mem::take(&mut el.children)
                            .into_iter()
                            .enumerate()
                            .map(|(i, c)| (i, RowNode::Owned(Box::new(c))))
                            .collect()
                    }
                };
                if kids.is_empty() {
                    continue;
                }
                kids.reverse();
                RowChildren::Els(kids)
            };
            frames.push(RowFrame {
                path,
                rel_path,
                group,
                inert,
                selection_off,
                in_secure,
                is_row,
                had_child_text,
                pending_before_len: None,
                children,
            });
            continue;
        }

        let Some(frame) = frames.last_mut() else {
            break;
        };
        if let Some(before_len) = frame.pending_before_len.take()
            && texts.len() > before_len
        {
            if frame.had_child_text {
                texts[before_len].tab_before = frame.is_row;
            }
            frame.had_child_text = true;
        }
        match &mut frame.children {
            RowChildren::Els(kids) => {
                let Some((i, child)) = kids.pop() else {
                    frames.pop();
                    continue;
                };
                let child_key = child.as_el().key.as_deref();
                let child_path = crate::runtime::flatten::node_path(&frame.path, child_key, i);
                let child_rel = crate::runtime::flatten::node_path(&frame.rel_path, child_key, i);
                frame.pending_before_len = Some(texts.len());
                pending = Some(RowEnter {
                    node: child,
                    path: child_path,
                    rel_path: child_rel,
                    parent_group: frame.group.clone(),
                    parent_inert: frame.inert,
                    parent_selection_off: frame.selection_off,
                    parent_in_secure: frame.in_secure,
                });
            }
            RowChildren::Virtual { owner, keys, next } => {
                if *next >= keys.len() {
                    frames.pop();
                    continue;
                }
                let inner_r = *next;
                *next += 1;
                let inner_key = keys[inner_r].as_str();
                let (Some(nw), Some(inner_rows)) =
                    (nested.as_deref_mut(), owner.as_el().cold.virtual_rows.as_ref())
                else {
                    frames.pop();
                    continue;
                };
                nw.remaining_rows = nw.remaining_rows.saturating_sub(1);
                nw.built_rows = nw.built_rows.saturating_add(1);
                let mut inner_row =
                    inner_rows.build_row_unrecorded(nw.state, inner_r).key(inner_key);
                let child_path =
                    crate::runtime::flatten::node_path(&frame.path, Some(inner_key), inner_r);
                let child_rel =
                    crate::runtime::flatten::node_path(&frame.rel_path, Some(inner_key), inner_r);
                if !crate::input::key_diagnostics::clean(&inner_row) {
                    let _ = crate::input::key_diagnostics::repair_at(&mut inner_row, &child_path);
                }
                frame.pending_before_len = Some(texts.len());
                pending = Some(RowEnter {
                    node: RowNode::Owned(Box::new(inner_row)),
                    path: child_path,
                    rel_path: child_rel,
                    parent_group: frame.group.clone(),
                    parent_inert: frame.inert,
                    parent_selection_off: frame.selection_off,
                    parent_in_secure: frame.in_secure,
                });
            }
        }
    }
}
