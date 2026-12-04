//! Structural equality predicates for memoized `El` placeholders, visuals, cold state and handlers.
use super::*;

fn same_visual_cold(a: &crate::el::VisualCold, b: &crate::el::VisualCold) -> bool { a.same(b) }

pub(in crate::runtime) fn same_visual(a: &Visual, b: &Visual) -> bool {
    let Visual { fill, radius, opacity, box_paint, cold } = b;
    a.fill == *fill && a.radius.to_bits() == radius.to_bits() && a.opacity == *opacity
        && (crate::cold::Cold::ptr_eq(&a.box_paint, box_paint) || *a.box_paint == **box_paint)
        && (crate::cold::Cold::ptr_eq(&a.cold, cold) || same_visual_cold(&a.cold, cold))
}

fn same_el_cold(a: &crate::el::ElCold, b: &crate::el::ElCold, expanded_virtual_root: bool) -> bool {
    a.same(b, expanded_virtual_root)
}

fn same_handlers(
    a: &crate::cold::Cold<crate::el::Handlers>,
    b: &crate::cold::Cold<crate::el::Handlers>,
) -> bool {
    crate::cold::Cold::ptr_eq(a, b) || a.same(b)
}

/// Exhaustively checks that `el` has not been mutated by builders after `Built::placeholder`
/// returned it (apart from `key` and `virtual_mount`, which flattening handles explicitly).
/// `expanded`: `el` is the placeholder after `El::expand_memo` copied the shared children in.
pub(in crate::runtime) fn same_root_el(el: &El, built: &crate::memo::Built, expanded: bool) -> bool {
    let base = &built.root;
    let El {
        style,
        vis,
        children: _,
        key: _,
        text,
        handlers,
        memo: _,
        cold,
        scale,
        flags,
        role,
        vis_flags,
        #[cfg(debug_assertions)]
        key_source: _,
    } = base;
    // Flags flattening handles itself, or that only describe the children.
    let ignored = crate::el::ElFlags::HAS_VIRTUAL | crate::el::ElFlags::MEMO_EXTENDED | crate::el::ElFlags::VIRTUAL_MOUNT;
    let mut a = el.flags;
    let mut b = *flags;
    a.set(ignored, false);
    b.set(ignored, false);

    let expanded_virtual_root = expanded && cold.virtual_rows.is_some();
    let same_style = if expanded_virtual_root {
        let bp = style.padding();
        let pt = |p: taffy::style::LengthPercentage| match p.expand() {
            taffy::style::ExpandedLengthPercentage::Length(x) => Some(x),
            _ => None,
        };
        if cold.virtual_grid.is_some_and(crate::el::virtual_list::VirtualGridSpec::is_active) {
            false
        } else if cold.virtual_axis == Some(crate::el::virtual_list::VirtualAxis::Horizontal) {
            if let (Some(left), Some(right)) = (pt(bp.left), pt(bp.right)) {
                let mut s = el.style.clone();
                s.set_pad_left(left);
                s.set_pad_right(right);
                s == *style
            } else {
                el.style == *style
            }
        } else if let (Some(top), Some(bottom)) = (pt(bp.top), pt(bp.bottom)) {
            let mut s = el.style.clone();
            s.set_pad_top(top);
            s.set_pad_bottom(bottom);
            s == *style
        } else {
            el.style == *style
        }
    } else {
        el.style == *style
    };
    (expanded || (el.children.is_empty() && el.memo_children().is_some_and(|mc| Rc::ptr_eq(mc, &built.children))))
        && el.role == *role
        && a == b
        && el.vis_flags == *vis_flags
        && same_style
        && same_visual(&el.vis, vis)
        && match (&el.text, text) {
            (None, None) => true,
            (Some(ta), Some(tb)) => crate::cold::SharedBox::ptr_eq(ta, tb),
            _ => false,
        }
        && same_handlers(&el.handlers, handlers)
        && el.scale == *scale
        && cold.live.is_empty()
        && cold.input.is_none()
        && (crate::cold::Cold::ptr_eq(&el.cold, cold) || same_el_cold(&el.cold, cold, expanded_virtual_root))
}
