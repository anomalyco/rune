//! Scroll bar stories: always-visible, growing, styled and two-axis feeds.

use rune::{El, col, el, row, text};
use rune_kit::*;

use super::flip;
use crate::G;

pub(crate) fn scroll_bar_basic(_: &G, k: &Kit, _: &mut Vec<El>) -> El {
    scroll_feed(k, 24, None)
}

/// A feed whose button lengthens or shortens what follows its rows, so its thumb glides to each
/// new length.
pub(crate) fn scroll_bar_grow(s: &G, k: &Kit, _: &mut Vec<El>) -> El {
    col().gap(8.0)
        .child(Button::new("Change rows").on_press(flip("more")).build(k).key("more"))
        .child(scroll_feed(k, 12, Some(if s.is("more") { 600.0 } else { 0.0 })))
}

/// An always-visible thin scroll bar with custom `track_inset`, `min_thumb`, and `track` /
/// `track_hover` trough fills.
pub(crate) fn scroll_bar_styled(_: &G, k: &Kit, _: &mut Vec<El>) -> El {
    let style = ScrollBarStyle::native(k.c.border_base, k.c.border_strong)
        .inside()
        .always_visible()
        .track_inset(8.0)
        .min_thumb(40.0)
        .track(k.c.layer_02)
        .track_hover(k.c.surface_hover);
    scroll_feed_with(k, 24, None, style)
}

/// A two-axis `scroll_xy` viewport with both vertical and horizontal scroll bars leaving the
/// bottom-end corner clear.
pub(crate) fn scroll_bar_xy(s: &G, k: &Kit, _: &mut Vec<El>) -> El {
    let always = s.is("xy-always");
    let grid = col().w(760.0).padding(8.0).gap(4.0).children((0..24).map(|r| {
        row()
            .key(format!("xy-row-{r}"))
            .w_full()
            .h(30.0)
            .px(10.0)
            .gap(16.0)
            .center_y()
            .radius(k.radius.sm)
            .fill(if r % 2 == 0 { k.c.layer_02 } else { k.c.layer_01 })
            .children((0..6).map(|c| {
                text(format!("r{:02} · col {} · payload_{}_{}", r + 1, c + 1, r, c))
                    .key(format!("cell-{r}-{c}"))
                    .font(k.ty.mono)
                    .color(if c == 0 { k.c.text_base } else { k.c.text_muted })
                    .single_line()
            }))
    }));
    let viewport = col()
        .key("xy-feed")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll_xy()
        .child(grid);
    let viewport = if always {
        let style = ScrollBarStyle::from_kit(k).always_visible();
        viewport.scroll_bars_xy_styled(style, style.horizontal())
    } else {
        viewport.scroll_bars_xy(k)
    };
    col()
        .key("xy-story")
        .gap(10.0)
        .child(
            Switch::new(always)
                .label("Always visible")
                .on_toggle(|s: &mut G| s.flip("xy-always"))
                .build(k)
                .key("xy-always-toggle"),
        )
        .child(
            col()
                .key("xy-panel")
                .w(420.0)
                .h(260.0)
                .radius(k.radius.md)
                .fill(k.c.layer_01)
                .border(1.0, k.c.border_weak)
                .clip_soft(k.radius.md)
                .child(viewport),
        )
}

pub(crate) fn scroll_feed(k: &Kit, rows: usize, tail: Option<f32>) -> El {
    scroll_feed_with(k, rows, tail, ScrollBarStyle::from_kit(k))
}

pub(crate) fn scroll_feed_with(k: &Kit, rows: usize, tail: Option<f32>, style: ScrollBarStyle) -> El {
    col()
        .key("panel")
        .w(360.0)
        .h(260.0)
        .radius(k.radius.md)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_weak)
        .clip_soft(k.radius.md)
        .child(
            col()
                .key("feed")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .padding(8.0)
                .gap(4.0)
                .scroll(rune::ScrollSpec { stick_bottom: false })
                .children((0..rows).map(|i| {
                    row()
                        .key(format!("item-{i}"))
                        .w_full()
                        .h(32.0)
                        .px(10.0)
                        .center_y()
                        .justify_between()
                        .radius(k.radius.sm)
                        .child(text(format!("Build step {:02}", i + 1)).font(k.ty.ui_compact).color(k.c.text_base))
                        .child(text(format!("{} ms", 12 + i * 7)).font(k.ty.small).color(k.c.text_muted))
                }))
                .children(tail.map(|h| el().key("tail").w_full().h(h)))
                .scroll_bar_styled(style),
        )
}
