//! Regression tests for #13982: with `TableShrink::Optimal`, the sticky first column's opaque fill
//! must not paint over the `table_frame` inset ring or the `table_body` outer and inset shadows.

use rune::render::{KIND_INSET, KIND_RECT, KIND_SHADOW};
use rune::runtime::ElementInfo;
use rune::{Color, Cx, El, Env, Runtime, Shadow, col};

use crate::Kit;
use crate::markdown::{Markdown, MarkdownStyle, TableShrink};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };

const WIDE_TABLE: &str = concat!(
    "| Zone | Component | Team | Ingress | Egress |\n",
    "|---|---|---|---|---|\n",
    "| ap-south-1 | auth-proxy | Identity | 123,456.78 MB | 234,567.89 MB |\n",
    "| eu-north-1 | index-node | Storage | 345,678.90 MB | 456,789.01 MB |\n",
);

fn table_view(style: &MarkdownStyle, _: &mut Cx<MarkdownStyle>) -> El {
    let md = Markdown::new(WIDE_TABLE).scroll_wide(true).render(style).key("md");
    col().w_full().h_full().fill(Color::WHITE).padding(20.0).child(col().w(420.0).child(md))
}

fn build_rt(style: MarkdownStyle, dark: bool, scale: f32, dx: f32, srgb: bool) -> Runtime<MarkdownStyle> {
    let mut rt = Runtime::new(style.text_width(420.0), table_view, (460.0, 220.0), Env::new(dark, scale));
    if !srgb {
        rt.set_srgb_blend(false);
    }
    rt.set_wheel_glide(false);
    rt.frame(0.0);
    if dx > 0.0 {
        let vp = find_suffix(&rt, "/scroll").rect;
        rt.wheel_xy(vp[0] + vp[2] * 0.5, vp[1] + vp[3] * 0.5, -dx, 0.0);
        rt.frame(1.0 / 60.0);
        rt.settle_all();
        rt.frame(1.0);
    }
    rt
}

fn try_suffix<S>(rt: &Runtime<S>, suffix: &str) -> Option<ElementInfo> {
    rt.elements().into_iter().find(|e| !e.exiting && e.path.ends_with(suffix))
}

fn find_suffix<S>(rt: &Runtime<S>, suffix: &str) -> ElementInfo {
    try_suffix(rt, suffix).unwrap_or_else(|| panic!("missing element ending with {suffix:?}"))
}

fn table_rect<S>(rt: &Runtime<S>) -> [f32; 4] {
    rt.elements().into_iter().find(|e| !e.exiting && e.role == "table").expect("missing role=table").rect
}

fn approx_color(a: [f32; 4], b: [f32; 4]) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-3)
}

fn approx_rect(a: [f32; 4], b: [f32; 4]) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() < 2.0)
}

fn world_rect(rt: &Runtime<MarkdownStyle>, i: &rune::render::Instance) -> [f32; 4] {
    let nodes = rt.spatial_nodes();
    let (mut ox, mut oy) = (0.0, 0.0);
    let mut sid = usize::from(i.spatial_id());
    for _ in 0..4 {
        let Some(sn) = (sid != 0).then(|| nodes.get(sid)).flatten() else { break };
        ox += sn.offset[0];
        oy += sn.offset[1];
        sid = ((sn.meta >> 8) & 0xFF) as usize;
    }
    [i.rect[0] + ox, i.rect[1] + oy, i.rect[2], i.rect[3]]
}

fn last_fill_index(rt: &Runtime<MarkdownStyle>, rect: [f32; 4], color: Color) -> usize {
    let want = color.premul(1.0);
    rt.instances
        .iter()
        .rposition(|i| i.params[1] == KIND_RECT && approx_color(i.fill, want) && approx_rect(world_rect(rt, i), rect))
        .unwrap_or_else(|| {
            let seen: Vec<_> = rt
                .instances
                .iter()
                .filter(|i| i.params[1] == KIND_RECT && approx_color(i.fill, want))
                .map(|i| (i.rect, world_rect(rt, i), i.spatial_id()))
                .collect();
            panic!("missing KIND_RECT fill {want:?} at {rect:?}; seen={seen:?}")
        })
}

#[test]
fn sticky_frame_ring_paints_after_first_column_fill_without_duplication() {
    let want_red = RED.premul(1.0);
    for pad in [2.0, 0.0] {
        for dx in [0.0, 80.0] {
            let style = MarkdownStyle::neutral(false)
                .table_frame(Color::WHITE, RED, pad)
                .table_shrink(TableShrink::Optimal);
            let rt = build_rt(style, false, 1.0, dx, false);
            let decor = table_rect(&rt);
            let overlay = find_suffix(&rt, "/frame-ring");
            assert_eq!(overlay.rect, decor, "pad={pad} dx={dx}: frame-ring must match decor rect");
            assert!(overlay.inert, "pad={pad} dx={dx}: frame-ring must be inert");
            assert!(try_suffix(&rt, "/tb-ring").is_none(), "no body card means no tb-ring");

            let r0_c0 = find_suffix(&rt, "/r0/c0");
            if dx > 0.0 {
                assert!(r0_c0.stuck_xy[0] > 1.0, "pad={pad}: expected sticky col 0 to stick");
            }
            let c0_idx = last_fill_index(&rt, r0_c0.rect, Color::WHITE);
            let ring_indices: Vec<usize> = rt
                .instances
                .iter()
                .enumerate()
                .filter(|(_, i)| i.params[1] == KIND_INSET && approx_color(i.fill, want_red))
                .map(|(idx, _)| idx)
                .collect();
            assert_eq!(ring_indices.len(), 1, "pad={pad} dx={dx}: frame ring must be emitted once");
            assert!(
                ring_indices[0] > c0_idx,
                "pad={pad} dx={dx}: frame ring ({}) must paint after sticky r0/c0 fill ({c0_idx})",
                ring_indices[0],
            );
        }
    }

    // Non-optimal and transparent hairline tables keep the original element tree.
    let widest = MarkdownStyle::neutral(false)
        .table_frame(Color::WHITE, RED, 2.0)
        .table_shrink(TableShrink::WidestFirst);
    let rt_w = build_rt(widest, false, 1.0, 0.0, false);
    assert!(try_suffix(&rt_w, "/frame-ring").is_none() && try_suffix(&rt_w, "/tb-ring").is_none());

    let hairline = MarkdownStyle::neutral(false)
        .table_outline(None)
        .table_header_fill(Color::TRANSPARENT)
        .table_shrink(TableShrink::Optimal);
    let rt_h = build_rt(hairline, false, 1.0, 0.0, false);
    assert!(try_suffix(&rt_h, "/frame-ring").is_none() && try_suffix(&rt_h, "/tb-ring").is_none());
}

#[test]
fn sticky_card_and_inset_body_shadows_paint_after_first_column_and_stay_stationary() {
    for dark in [false, true] {
        let k = Kit::neutral(dark);
        let raised: Vec<_> = k.shadow_layers(&k.elevation.raised).collect();
        let ring_color = raised.iter().find(|s| !s.inset && s.blur == 0.0 && s.spread > 0.0).unwrap().color;
        let want_ring = ring_color.premul(1.0);
        let style = MarkdownStyle::from_kit(&k).table_card(&k).table_shrink(TableShrink::Optimal);

        let rt0 = build_rt(style.clone(), dark, 1.0, 0.0, false);
        let tb0 = find_suffix(&rt0, "/tb").rect;
        for (dx, rt) in [(0.0, rt0), (80.0, build_rt(style, dark, 1.0, 80.0, false))] {
            let tb = find_suffix(&rt, "/tb");
            let tb_ring = find_suffix(&rt, "/tb-ring");
            assert_eq!(tb.rect, tb0, "dark={dark} dx={dx}: tb stays stationary");
            assert_eq!(tb_ring.rect, tb.rect, "dark={dark} dx={dx}: tb-ring matches tb");
            assert!(tb_ring.inert, "dark={dark} dx={dx}: tb-ring must be inert");
            assert!(rt.presented_pose("tb").unwrap().shadows().is_empty(), "tb must not duplicate shadows");
            assert_eq!(rt.presented_pose("tb-ring").unwrap().shadows(), &raised[..]);

            if dx > 0.0 {
                assert!(find_suffix(&rt, "/r0/c0").stuck_xy[0] > 1.0, "dark={dark}: col 0 sticks");
            }
            let th_c0 = find_suffix(&rt, "/th/c0").rect;
            let head_fill_idx = last_fill_index(&rt, th_c0, k.c.layer_01);

            let outer_rings: Vec<usize> = rt
                .instances
                .iter()
                .enumerate()
                .filter(|(_, i)| {
                    i.params[1] == KIND_RECT
                        && i.fill == [0.0; 4]
                        && i.params[0] > 0.0
                        && approx_color(i.border, want_ring)
                })
                .map(|(idx, _)| idx)
                .collect();
            assert!(!outer_rings.is_empty(), "dark={dark} dx={dx}: expected outer card ring instances");
            assert!(
                outer_rings.iter().all(|&idx| idx > head_fill_idx),
                "dark={dark} dx={dx}: card ring {outer_rings:?} must paint after th/c0 fill ({head_fill_idx})",
            );

            let drops: Vec<usize> = rt
                .instances
                .iter()
                .enumerate()
                .filter(|(_, i)| i.params[1] == KIND_SHADOW && i.uv[2] > 0.0)
                .map(|(idx, _)| idx)
                .collect();
            assert!(!drops.is_empty(), "dark={dark} dx={dx}: outer drop shadow must punch interior hole");
            assert!(
                drops.iter().all(|&idx| idx > head_fill_idx),
                "dark={dark} dx={dx}: drop shadow {drops:?} must paint after th/c0 fill ({head_fill_idx})",
            );
        }
    }

    // `table_body` with an inset shadow outline and a transparent frame ring.
    let inset_ring = Shadow { spread: 0.5, color: RED, inset: true, ..Shadow::default() };
    let want_red = RED.premul(1.0);
    for dx in [0.0, 80.0] {
        let style = MarkdownStyle::neutral(false)
            .table_frame(Color::WHITE, Color::TRANSPARENT, 2.0)
            .table_body(Color::WHITE, 4.0, &[inset_ring])
            .table_shrink(TableShrink::Optimal);
        let rt = build_rt(style, false, 1.0, dx, false);
        assert!(try_suffix(&rt, "/frame-ring").is_none(), "transparent frame ring skips overlay");
        let r0_idx = last_fill_index(&rt, find_suffix(&rt, "/r0/c0").rect, Color::WHITE);
        let r1_idx = last_fill_index(&rt, find_suffix(&rt, "/r1/c0").rect, Color::WHITE);
        let insets: Vec<usize> = rt
            .instances
            .iter()
            .enumerate()
            .filter(|(_, i)| i.params[1] == KIND_INSET && approx_color(i.fill, want_red))
            .map(|(idx, _)| idx)
            .collect();
        assert_eq!(insets.len(), 1, "dx={dx}: body inset shadow must be emitted once");
        assert!(
            insets[0] > r0_idx.max(r1_idx),
            "dx={dx}: body inset shadow ({}) must paint after sticky body fills ({r0_idx}, {r1_idx})",
            insets[0],
        );
    }
}

#[test]
fn outline_overlays_pass_through_link_clicks_and_scrollbar_drags() {
    type App = (MarkdownStyle, Vec<String>);
    const LINK_TABLE: &str = concat!(
        "| Zone | Component | Team | Ingress | Egress | Total |\n",
        "|---|---|---|---|---|---|\n",
        "| [alpha](https://example.com/a) | [beta](https://example.com/b) | Identity | 123,456.78 MB | 234,567.89 MB | 345,678.90 MB |\n",
        "| gamma | delta | Storage | 456,789.01 MB | 567,890.12 MB | 678,901.23 MB |\n",
    );
    fn view((style, _): &App, _: &mut Cx<App>) -> El {
        let md = Markdown::new(LINK_TABLE)
            .scroll_wide(true)
            .on_link(|app: &mut App, url| app.1.push(url.to_owned()))
            .render(style)
            .key("md");
        col().w_full().h_full().padding(16.0).child(col().w(420.0).child(md))
    }

    let k = Kit::neutral(false);
    let style = MarkdownStyle::from_kit(&k)
        .table_card(&k)
        .table_shrink(TableShrink::Optimal)
        .table_scroll_bar(k.c.border_muted, k.c.border_strong)
        .text_width(420.0);
    let mut rt = Runtime::new((style, Vec::new()), view, (460.0, 200.0), Env::new(false, 1.0));
    rt.frame(0.0);
    assert!(try_suffix(&rt, "/frame-ring").is_some() && try_suffix(&rt, "/tb-ring").is_some());

    for url in ["https://example.com/a", "https://example.com/b"] {
        let (x, y) = rt.find(url).unwrap_or_else(|| panic!("missing link {url}"));
        rt.pointer_move(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.1, ["https://example.com/a", "https://example.com/b"]);

    let r1 = find_suffix(&rt, "/r1").rect;
    rt.pointer_move(r1[0] + 24.0, r1[1] + r1[3] * 0.5);
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    let bar_op = find_suffix(&rt, "/scroll-bar").opacity;
    assert!(bar_op > 0.9, "overlay scrollbar must reveal on hover through overlays: {bar_op}");

    let th0 = find_suffix(&rt, "/th").rect;
    let tb0 = find_suffix(&rt, "/tb-ring").rect;
    let slot = find_suffix(&rt, "/thumb-slot").rect;
    let (tx, ty) = (slot[0] + slot[2] * 0.5, slot[1] + slot[3] * 0.5);
    rt.pointer_move(tx, ty);
    rt.pointer_down(tx, ty);
    rt.pointer_move(tx + 80.0, ty);
    rt.pointer_up(tx + 80.0, ty);
    rt.frame(1.0 / 60.0);
    let th1 = find_suffix(&rt, "/th").rect;
    assert!(
        th1[0] < th0[0] - 20.0,
        "scrollbar drag must scroll through overlays: th0={th0:?} th1={th1:?} slot={slot:?}",
    );
    assert_eq!(find_suffix(&rt, "/tb-ring").rect, tb0, "tb-ring stays stationary during drag");
}
