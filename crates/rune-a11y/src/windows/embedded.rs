//! Single-cell (`U+FFFC`) embedded-object `ITextRangeProvider` support for textless UIA controls
//! (such as icon-only buttons, inline hyperlinks without child `TextRun`s, checkboxes, and images)
//! inside `Role::Document` / `Role::RootWebArea`.
//!
//! NVDA's `UIAWebTextInfo.getTextWithFields` returns `[]` (`"blank"`) for collapsed text ranges.
//! Representing textless embedded controls as a non-collapsed `[0, 1]` `U+FFFC` slot (matching
//! Chromium/Edge UIA) lets `RangeFromChild` and `ITextChildProvider::TextRange` keep
//! `isCollapsed == false` and `GetEnclosingElement() == child` without mutating `DocumentRange`
//! `GetText` output.

#![allow(non_upper_case_globals)]
#![forbid(unsafe_code)]

use core::cmp::Ordering;
use core::ptr;
use core::sync::atomic::Ordering as AtomicOrdering;
use std::sync::{Arc, RwLock, Weak};

use rune_core::com::{BStr, ComPtr, ComResult};
use rune_win32::Win32::{
    System::{Com::SAFEARRAY, Variant::VARIANT},
    UI::Accessibility::*,
};

use crate::long_text::long_text;
use crate::text::{TextPosition, TextRange, TextRangePropertyValue};
use crate::{
    A11yTree, Action, ActionData, ActionRequest, FilterResult, NodeId, NodeRef, Rect, Role,
    ScrollHint, common_filter as filter,
};

use super::com::IRawElementProviderSimple;
use super::context::Context;
use super::document::{insertion_range, is_strict_descendant_in_text_scope, is_text_boundary};
use super::document_search::style_id_for_node;
use super::text::PlatformRange;
use super::text_move::{
    State, move_forward_to_end, move_position, position_from_endpoint, set_endpoint_position,
    snapshot_states, uia_catch, upgrade_range, validate_live_in_context, validate_live_range,
};
use super::util::{
    AnnotationTypes, Variant, element_not_available, element_not_enabled, invalid_arg,
    locale_lcid_variant, reserved_not_supported_value, safe_array_from_com_slice,
    safe_array_from_f64_slice,
};

/// Unicode Object Replacement Character (`U+FFFC`) exposed for a non-collapsed embedded control.
const OBJ_REPLACEMENT: u16 = 0xFFFC;
pub(super) const OBJ_REPLACEMENT_STR: &str = "\u{FFFC}";

/// Whether a textless `child` inside `root` should receive a non-collapsed 1-cell `U+FFFC` range.
pub(super) fn is_embedded_object(root: &NodeRef<'_>, child: &NodeRef<'_>) -> bool {
    matches!(root.role(), Role::Document | Role::RootWebArea)
        && !is_text_boundary(child)
        && filter(child) == FilterResult::Include
        && matches!(
            child.role(),
            Role::Button
                | Role::DefaultButton
                | Role::Link
                | Role::CheckBox
                | Role::Switch
                | Role::RadioButton
                | Role::Tab
                | Role::MenuItem
                | Role::MenuItemCheckBox
                | Role::MenuItemRadio
                | Role::MenuListOption
                | Role::ListBoxOption
                | Role::ComboBox
                | Role::Slider
                | Role::SpinButton
                | Role::Image
        )
}

pub(super) fn resolve<'a>(
    tree: &'a A11yTree,
    root: NodeId,
    child: NodeId,
) -> ComResult<(NodeRef<'a>, NodeRef<'a>)> {
    let root_node = tree.node_by_id(root).ok_or_else(element_not_available)?;
    if !root_node.supports_text_ranges() || long_text(&root_node).is_some() {
        return Err(element_not_available());
    }
    let child_node = tree.node_by_id(child).ok_or_else(element_not_available)?;
    if !is_strict_descendant_in_text_scope(&child_node, root) {
        return Err(element_not_available());
    }
    Ok((root_node, child_node))
}

fn anchor_range<'a>(root: NodeRef<'a>, child: &NodeRef<'a>) -> ComResult<TextRange<'a>> {
    insertion_range(root, child).ok_or_else(element_not_available)
}

fn validate_unit(unit: TextUnit) -> ComResult<()> {
    match unit {
        TextUnit_Character | TextUnit_Format | TextUnit_Word | TextUnit_Line
        | TextUnit_Paragraph | TextUnit_Page | TextUnit_Document => Ok(()),
        _ => Err(invalid_arg()),
    }
}

fn embedded_endpoint(start: u8, end: u8, ep: TextPatternRangeEndpoint) -> ComResult<u8> {
    match ep {
        TextPatternRangeEndpoint_Start => Ok(start),
        TextPatternRangeEndpoint_End => Ok(end),
        _ => Err(invalid_arg()),
    }
}

fn set_embedded_endpoint(
    start: &mut u8,
    end: &mut u8,
    ep: TextPatternRangeEndpoint,
    at: u8,
) -> ComResult<()> {
    let at = at.min(1);
    match ep {
        TextPatternRangeEndpoint_Start => {
            *start = at;
            *end = (*end).max(at);
            Ok(())
        }
        TextPatternRangeEndpoint_End => {
            *end = at;
            *start = (*start).min(at);
            Ok(())
        }
        _ => Err(invalid_arg()),
    }
}

#[inline]
fn embedded_slot(anchor: &TextPosition<'_>) -> i8 {
    // Place embedded endpoints strictly inside `[doc_start, doc_end]` for every non-empty document:
    // after `doc_start` (slot +1) at the document start, and before `anchor` (slot -1) everywhere
    // else so trailing buttons precede the following block and inline links stay inside their host.
    if anchor.is_document_start() { 1 } else { -1 }
}

enum Ep<'a> {
    Run(NodeId, TextPosition<'a>),
    Embedded {
        root: NodeId,
        child: NodeRef<'a>,
        anchor: TextPosition<'a>,
        offset: u8,
    },
}

fn extract_ep<'a>(
    tree: &'a A11yTree,
    state: &State,
    ep: TextPatternRangeEndpoint,
) -> ComResult<Ep<'a>> {
    match state {
        State::Runs(weak) => {
            let range = upgrade_range(weak, tree)?;
            let pos = position_from_endpoint(&range, ep)?;
            Ok(Ep::Run(range.node().id(), pos))
        }
        State::Embedded {
            root,
            child,
            start,
            end,
        } => {
            let (root_node, child_node) = resolve(tree, *root, *child)?;
            let offset = embedded_endpoint(*start, *end, ep)?;
            let anchor = anchor_range(root_node, &child_node)?.start();
            Ok(Ep::Embedded {
                root: *root,
                child: child_node,
                anchor,
                offset,
            })
        }
        State::Long { .. } => Err(invalid_arg()),
    }
}

pub(super) fn compare_states(tree: &A11yTree, mine: &State, theirs: &State) -> ComResult<bool> {
    match (mine, theirs) {
        (
            State::Embedded {
                root: r1,
                child: c1,
                start: s1,
                end: e1,
            },
            State::Embedded {
                root: r2,
                child: c2,
                start: s2,
                end: e2,
            },
        ) => {
            resolve(tree, *r1, *c1)?;
            resolve(tree, *r2, *c2)?;
            Ok(r1 == r2 && c1 == c2 && s1 == s2 && e1 == e2)
        }
        _ => {
            validate_live_range(tree, mine)?;
            validate_live_range(tree, theirs)?;
            Ok(false)
        }
    }
}

pub(super) fn compare_endpoints(
    tree: &A11yTree,
    mine: &State,
    ep1: TextPatternRangeEndpoint,
    theirs: &State,
    ep2: TextPatternRangeEndpoint,
) -> ComResult<i32> {
    if matches!(mine, State::Long { .. }) || matches!(theirs, State::Long { .. }) {
        validate_live_range(tree, mine)?;
        validate_live_range(tree, theirs)?;
        return Err(invalid_arg());
    }
    let a = extract_ep(tree, mine, ep1)?;
    let b = extract_ep(tree, theirs, ep2)?;
    let (ra, pa, sa) = match &a {
        Ep::Run(r, p) => (*r, p, 0i8),
        Ep::Embedded { root, anchor, .. } => (*root, anchor, embedded_slot(anchor)),
    };
    let (rb, pb, sb) = match &b {
        Ep::Run(r, p) => (*r, p, 0i8),
        Ep::Embedded { root, anchor, .. } => (*root, anchor, embedded_slot(anchor)),
    };
    if ra != rb {
        return Err(invalid_arg());
    }
    let ord = pa
        .partial_cmp(pb)
        .ok_or_else(invalid_arg)?
        .then_with(|| sa.cmp(&sb))
        .then_with(|| match (&a, &b) {
            (
                Ep::Embedded {
                    child: ca,
                    root: r,
                    offset: oa,
                    ..
                },
                Ep::Embedded {
                    child: cb,
                    offset: ob,
                    ..
                },
            ) => {
                if ca.id() == cb.id() {
                    oa.cmp(ob)
                } else {
                    ca.relative_index_path(*r).cmp(&cb.relative_index_path(*r))
                }
            }
            _ => Ordering::Equal,
        });
    Ok(ord as i32)
}

pub(super) fn pack_bounding_rects(
    rects: Vec<Rect>,
    context: &Context,
) -> ComResult<*mut SAFEARRAY> {
    if rects.is_empty() {
        return Ok(ptr::null_mut());
    }
    let origin = context.client_top_left()?;
    let mut out = Vec::<f64>::with_capacity(rects.len() * 4);
    for rect in rects {
        let (left, top) = (rect.x0 + origin.x, rect.y0 + origin.y);
        let (width, height) = (rect.width(), rect.height());
        if left.is_finite()
            && top.is_finite()
            && width.is_finite()
            && height.is_finite()
            && width >= 0.0
            && height >= 0.0
        {
            out.extend_from_slice(&[left, top, width, height]);
        }
    }
    if out.is_empty() {
        Ok(ptr::null_mut())
    } else {
        safe_array_from_f64_slice(&out)
    }
}

fn to_run_range<'a>(tree: &'a A11yTree, state: &State) -> ComResult<TextRange<'a>> {
    match state {
        State::Runs(weak) => upgrade_range(weak, tree),
        State::Embedded { root, child, .. } => {
            let (root_node, child_node) = resolve(tree, *root, *child)?;
            anchor_range(root_node, &child_node)
        }
        State::Long { .. } => Err(invalid_arg()),
    }
}

fn finish_run_move(pos: TextPosition<'_>, unit: TextUnit, degenerate: bool) -> ComResult<State> {
    let mut range = pos.to_degenerate_range();
    if !degenerate && !pos.is_document_end() {
        range.set_end(move_forward_to_end(pos, unit)?);
    }
    Ok(State::Runs(range.downgrade()))
}

impl PlatformRange {
    pub(crate) fn new_state(context: &Weak<Context>, state: State) -> Self {
        Self {
            context: context.clone(),
            state: RwLock::new(state),
        }
    }

    pub(super) fn read_embedded<F, T>(&self, f: F) -> Option<ComResult<T>>
    where
        F: FnOnce(NodeRef<'_>, NodeRef<'_>, &Arc<Context>, u8, u8) -> ComResult<T>,
    {
        let (root, child, start, end) = match *self.read_state() {
            State::Embedded {
                root,
                child,
                start,
                end,
            } => (root, child, start, end),
            State::Runs(_) | State::Long { .. } => return None,
        };
        Some(uia_catch(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            let (root_node, child_node) = resolve(&tree, root, child)?;
            f(root_node, child_node, &context, start, end)
        }))
    }

    pub(super) fn embedded_enclosing(
        &self,
    ) -> Option<ComResult<ComPtr<IRawElementProviderSimple>>> {
        self.read_embedded(|_, child, context, _, _| {
            Ok(context
                .get_or_create_platform_node(child.id())?
                .into_simple())
        })
    }

    pub(super) fn embedded_children(&self) -> Option<ComResult<*mut SAFEARRAY>> {
        self.read_embedded(|_, _, _, _, _| safe_array_from_com_slice(&[]))
    }

    pub(super) fn embedded_get_text(&self, max_length: i32) -> Option<ComResult<BStr>> {
        self.read_embedded(|_, _, _, start, end| {
            if start < end && max_length != 0 {
                BStr::from_wide(&[OBJ_REPLACEMENT])
            } else {
                BStr::from_wide(&[])
            }
        })
    }

    pub(super) fn embedded_bounding_rects(&self) -> Option<ComResult<*mut SAFEARRAY>> {
        self.read_embedded(|_, child, context, _, _| {
            pack_bounding_rects(child.bounding_box().into_iter().collect(), context)
        })
    }

    pub(super) fn embedded_attribute_value(
        &self,
        id: UIA_TEXTATTRIBUTE_ID,
    ) -> Option<ComResult<VARIANT>> {
        self.read_embedded(|root, child, _, start, end| {
            let val: Variant = match id {
                UIA_IsReadOnlyAttributeId => root.is_read_only().into(),
                UIA_StyleIdAttributeId => style_id_for_node(&child, root.id()).into(),
                UIA_CultureAttributeId => locale_lcid_variant(child.language()),
                UIA_CaretPositionAttributeId => {
                    let pos = if start != end {
                        CaretPosition_Unknown
                    } else if start == 0 {
                        CaretPosition_BeginningOfLine
                    } else {
                        CaretPosition_EndOfLine
                    };
                    pos.into()
                }
                UIA_AnnotationTypesAttributeId => {
                    Variant::from(TextRangePropertyValue::Single(None::<AnnotationTypes>))
                }
                _ => reserved_not_supported_value()?.into(),
            };
            Ok(val.into_raw())
        })
    }

    pub(super) fn embedded_move_endpoint_by_range(
        &self,
        ep: TextPatternRangeEndpoint,
        other: &PlatformRange,
        other_ep: TextPatternRangeEndpoint,
    ) -> Option<ComResult<()>> {
        let (mine, theirs) = snapshot_states(self, other);
        if !matches!(mine, State::Embedded { .. }) && !matches!(theirs, State::Embedded { .. }) {
            return None;
        }
        Some(uia_catch(|| {
            let mine_ctx = self.upgrade_context()?;
            let their_ctx = if ptr::eq(self, other) {
                Arc::clone(&mine_ctx)
            } else {
                other.upgrade_context()?
            };
            if !Arc::ptr_eq(&mine_ctx, &their_ctx) {
                validate_live_in_context(&mine_ctx, self)?;
                validate_live_in_context(&their_ctx, other)?;
                return Err(invalid_arg());
            }
            let tree = mine_ctx.read_tree();
            let other_snap = (!ptr::eq(self, other)).then(|| other.read_state().clone());
            let mut state = self.write_state();
            let cur = state.clone();
            let rhs = other_snap.as_ref().unwrap_or(&cur);
            if let (
                State::Embedded {
                    root: r1,
                    child: c1,
                    mut start,
                    mut end,
                },
                State::Embedded {
                    root: r2,
                    child: c2,
                    start: s2,
                    end: e2,
                },
            ) = (&cur, rhs)
                && r1 == r2
                && c1 == c2
            {
                resolve(&tree, *r1, *c1)?;
                let at = embedded_endpoint(*s2, *e2, other_ep)?;
                set_embedded_endpoint(&mut start, &mut end, ep, at)?;
                *state = State::Embedded {
                    root: *r1,
                    child: *c1,
                    start,
                    end,
                };
                return Ok(());
            }
            let mut my_range = to_run_range(&tree, &cur)?;
            let other_range = to_run_range(&tree, rhs)?;
            if my_range.node().id() != other_range.node().id() {
                return Err(invalid_arg());
            }
            let pos = position_from_endpoint(&other_range, other_ep)?;
            set_endpoint_position(&mut my_range, ep, pos)?;
            *state = State::Runs(my_range.downgrade());
            Ok(())
        }))
    }

    pub(super) fn embedded_expand(&self, unit: TextUnit) -> Option<ComResult<()>> {
        if !matches!(*self.read_state(), State::Embedded { .. }) {
            return None;
        }
        Some(self.with_tree(|tree| {
            validate_unit(unit)?;
            let mut state = self.write_state();
            let State::Embedded { root, child, .. } = *state else {
                return Err(invalid_arg());
            };
            let (root_node, _) = resolve(tree, root, child)?;
            *state = if unit == TextUnit_Document {
                State::Runs(root_node.document_range().downgrade())
            } else {
                State::Embedded {
                    root,
                    child,
                    start: 0,
                    end: 1,
                }
            };
            Ok(())
        }))
    }

    pub(super) fn embedded_move(&self, unit: TextUnit, count: i32) -> Option<ComResult<i32>> {
        if !matches!(*self.read_state(), State::Embedded { .. }) {
            return None;
        }
        Some(self.with_tree(|tree| {
            validate_unit(unit)?;
            let mut state = self.write_state();
            let State::Embedded {
                root,
                child,
                start,
                end,
            } = *state
            else {
                return Err(invalid_arg());
            };
            let (root_node, child_node) = resolve(tree, root, child)?;
            if count == 0 {
                return Ok(0);
            }
            let degenerate = start == end;
            let anchor = anchor_range(root_node, &child_node)?.start();
            if unit == TextUnit_Document {
                let target = if count > 0 {
                    if anchor.is_document_end() && start == 1 {
                        return Ok(0);
                    }
                    anchor.document_end()
                } else {
                    if anchor.is_document_start() && start == 0 {
                        return Ok(0);
                    }
                    anchor.document_start()
                };
                *state = State::Runs(target.to_degenerate_range().downgrade());
                return Ok(if count > 0 { 1 } else { -1 });
            }
            if count > 0 {
                if unit == TextUnit_Character && start == 0 && anchor.is_document_end() {
                    if degenerate {
                        *state = State::Embedded {
                            root,
                            child,
                            start: 1,
                            end: 1,
                        };
                        return Ok(1);
                    }
                    return Ok(0);
                }
                if start == 0 && !anchor.is_document_end() {
                    let (pos, extra) = move_position(anchor, unit, false, count - 1)?;
                    *state = finish_run_move(pos, unit, degenerate)?;
                    return Ok(1i32.saturating_add(extra));
                }
                let (pos, moved) = move_position(anchor, unit, false, count)?;
                if moved != 0 {
                    *state = finish_run_move(pos, unit, degenerate)?;
                }
                return Ok(moved);
            }
            if unit == TextUnit_Character && start == 1 {
                let (pos, extra) = move_position(anchor, unit, false, count + 1)?;
                if extra != 0 {
                    *state = finish_run_move(pos, unit, degenerate)?;
                    return Ok((-1i32).saturating_add(extra));
                }
                *state = State::Embedded {
                    root,
                    child,
                    start: 0,
                    end: u8::from(!degenerate),
                };
                return Ok(-1);
            }
            let (pos, moved) = move_position(anchor, unit, false, count)?;
            if moved != 0 {
                *state = finish_run_move(pos, unit, degenerate)?;
            }
            Ok(moved)
        }))
    }

    pub(super) fn embedded_move_endpoint(
        &self,
        ep: TextPatternRangeEndpoint,
        unit: TextUnit,
        count: i32,
    ) -> Option<ComResult<i32>> {
        if !matches!(*self.read_state(), State::Embedded { .. }) {
            return None;
        }
        Some(self.with_tree(|tree| {
            validate_unit(unit)?;
            let mut state = self.write_state();
            let State::Embedded {
                root,
                child,
                mut start,
                mut end,
            } = *state
            else {
                return Err(invalid_arg());
            };
            let (root_node, child_node) = resolve(tree, root, child)?;
            let cur = embedded_endpoint(start, end, ep)?;
            if count == 0 {
                return Ok(0);
            }
            let anchor = anchor_range(root_node, &child_node)?;
            let to_end = ep == TextPatternRangeEndpoint_End;
            if count > 0 && cur == 0 {
                set_embedded_endpoint(&mut start, &mut end, ep, 1)?;
                let (pos, extra) = move_position(anchor.start(), unit, to_end, count - 1)?;
                if extra > 0 {
                    let mut range = anchor;
                    set_endpoint_position(&mut range, ep, pos)?;
                    *state = State::Runs(range.downgrade());
                } else {
                    *state = State::Embedded {
                        root,
                        child,
                        start,
                        end,
                    };
                }
                return Ok(1i32.saturating_add(extra));
            }
            if count < 0 && cur == 1 {
                set_embedded_endpoint(&mut start, &mut end, ep, 0)?;
                let (pos, extra) = move_position(anchor.start(), unit, to_end, count + 1)?;
                if extra < 0 {
                    let mut range = anchor;
                    set_endpoint_position(&mut range, ep, pos)?;
                    *state = State::Runs(range.downgrade());
                } else {
                    *state = State::Embedded {
                        root,
                        child,
                        start,
                        end,
                    };
                }
                return Ok((-1i32).saturating_add(extra));
            }
            let (pos, moved) = move_position(anchor.start(), unit, to_end, count)?;
            if moved != 0 {
                let mut range = anchor;
                set_endpoint_position(&mut range, ep, pos)?;
                *state = State::Runs(range.downgrade());
            }
            Ok(moved)
        }))
    }

    fn embedded_action<F>(&self, action: Action, f: F) -> Option<ComResult<()>>
    where
        F: FnOnce(
            NodeRef<'_>,
            NodeRef<'_>,
        ) -> ComResult<(NodeId, crate::TreeId, Option<ActionData>)>,
    {
        let (root, child) = match *self.read_state() {
            State::Embedded { root, child, .. } => (root, child),
            State::Runs(_) | State::Long { .. } => return None,
        };
        Some(uia_catch(|| {
            let context = self.upgrade_context()?;
            if context.is_placeholder.load(AtomicOrdering::SeqCst) {
                return Err(element_not_enabled());
            }
            let tree = context.read_tree();
            let (root_node, child_node) = resolve(&tree, root, child)?;
            if root_node.is_disabled() {
                return Err(element_not_enabled());
            }
            let (target_node, target_tree, data) = f(root_node, child_node)?;
            drop(tree);
            context.do_action(ActionRequest {
                action,
                target_tree,
                target_node,
                data,
            });
            Ok(())
        }))
    }

    pub(super) fn embedded_select(&self) -> Option<ComResult<()>> {
        self.embedded_action(Action::SetTextSelection, |root, child| {
            let (id, tid) = root.locate();
            let sel = anchor_range(root, &child)?.to_text_selection();
            Ok((id, tid, Some(ActionData::SetTextSelection(sel))))
        })
    }

    pub(super) fn embedded_scroll_into_view(&self, align_to_top: bool) -> Option<ComResult<()>> {
        self.embedded_action(Action::ScrollIntoView, |_, child| {
            let (id, tid) = child.locate();
            let hint = if align_to_top {
                ScrollHint::TopEdge
            } else {
                ScrollHint::BottomEdge
            };
            Ok((id, tid, Some(ActionData::ScrollHint(hint))))
        })
    }
}
