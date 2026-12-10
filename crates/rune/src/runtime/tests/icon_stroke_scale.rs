use super::*;
use crate::el::icon;
use crate::memo::memo;
use crate::render::KIND_GLYPH;
#[cfg(feature = "svg")]
use crate::render::KIND_IMAGE;
use crate::text::Icon;

/// Literal `Icon { name, view, body }` stays 100% source-compatible with no new pub fields.
static MONO_STROKE: Icon = Icon {
    name: "mono-stroke-rt",
    view: 24.0,
    body: r#"<path d="M2 12H22" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="butt"/>"#,
};

#[cfg(feature = "svg")]
static COLOR_STROKE: Icon = Icon {
    name: "color-stroke-rt",
    view: 24.0,
    body: r##"<path d="M2 12H22" fill="none" stroke="#ff0000" stroke-width="2" stroke-linecap="butt"/>"##,
};

#[test]
fn icon_stroke_scale_propagates_sanitizes_and_invalidates_memo_reuse() {
    struct State {
        scale: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        memo("icon-stroke-memo", (), || icon(&MONO_STROKE, 24.0)).icon_stroke_scale(s.scale)
    }

    let mut rt = Runtime::new(State { scale: 1.0 }, view, (32.0, 32.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let glyph_uv = |rt: &Runtime<State>| -> [f32; 4] {
        rt.instances.iter().find(|i| i.params[1] == KIND_GLYPH).expect("glyph instance").uv
    };
    let uv_one = glyph_uv(&rt);

    // Changing icon_stroke_scale on a memo root invalidates memo reuse and rasterizes a new glyph tile.
    rt.update(|s, _| s.scale = 0.5);
    rt.frame(0.0);
    let uv_half = glyph_uv(&rt);
    assert_ne!(uv_half, uv_one, "0.5x stroke_scale must invalidate memo reuse and allocate a distinct glyph tile");

    rt.update(|s, _| s.scale = 2.0);
    rt.frame(0.0);
    let uv_two = glyph_uv(&rt);
    assert_ne!(uv_two, uv_one);
    assert_ne!(uv_two, uv_half);

    // Non-positive and non-finite values sanitize to 1.0 and reuse the 1.0 glyph tile.
    for bad in [0.0, -1.0, f32::NAN, f32::INFINITY] {
        rt.update(|s, _| s.scale = bad);
        rt.frame(0.0);
        assert_eq!(glyph_uv(&rt), uv_one, "invalid scale {bad:?} must sanitize to 1.0 and reuse the 1.0 tile");
    }
}

#[cfg(feature = "svg")]
#[test]
fn color_icon_stroke_scale_updates_image_across_memo_reuse() {
    struct State {
        scale: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        memo("color-icon-stroke-memo", (), || icon(&COLOR_STROKE, 24.0)).icon_stroke_scale(s.scale)
    }

    let mut rt = Runtime::new(State { scale: 1.0 }, view, (32.0, 32.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let img_uv = |rt: &Runtime<State>| -> [f32; 4] {
        rt.instances.iter().find(|i| i.params[1] == KIND_IMAGE).expect("image instance").uv
    };
    let uv_one = img_uv(&rt);

    rt.update(|s, _| s.scale = 0.5);
    rt.frame(0.0);
    let uv_half = img_uv(&rt);
    assert_ne!(uv_half, uv_one, "0.5x color icon_stroke_scale must produce a distinct image atlas placement");

    rt.update(|s, _| s.scale = 1.0);
    rt.frame(0.0);
    assert_eq!(img_uv(&rt), uv_one, "returning to 1.0 must reuse the cached 1.0 colour icon image");
}
