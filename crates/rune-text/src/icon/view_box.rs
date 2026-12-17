//! SVG `viewBox` `Transform` mapping over `rune_text_types::icon::view_box`.

use rune_svg::Transform;

pub(super) use rune_text_types::icon::view_box::{
    resolve, skip_doctype, skip_markup_decl, skip_quoted,
};

/// Maps `viewBox = [min_x, min_y, width, height]` into a square `size × size` device-pixel box
/// following SVG's default `preserveAspectRatio="xMidYMid meet"`.
///
/// For the common square origin-zero box `[0, 0, v, v]`, returns `Transform::scale(size / v, size / v)`
/// directly so existing square icons produce bit-identical coverage.
pub(super) fn transform([vx, vy, vw, vh]: [f32; 4], size: f32) -> Transform {
    let (s, ox, oy) = if vw == vh {
        (size / vw, 0.0, 0.0)
    } else if vw > vh {
        let s = size / vw;
        (s, 0.0, (size - vh * s) * 0.5)
    } else {
        let s = size / vh;
        (s, (size - vw * s) * 0.5, 0.0)
    };
    let tx = if vx == 0.0 { ox } else { ox - vx * s };
    let ty = if vy == 0.0 { oy } else { oy - vy * s };
    if tx == 0.0 && ty == 0.0 {
        Transform::scale(s, s)
    } else {
        Transform::new(s, 0.0, 0.0, s, tx, ty)
    }
}
