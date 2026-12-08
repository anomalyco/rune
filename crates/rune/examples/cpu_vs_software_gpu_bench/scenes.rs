//! The three benchmark scenes and the handover-trigger state they share.

use bytemuck::Zeroable;
use rune::render::{Instance, NO_CLIP};
use rune::{Color, Cx, El, ScrollSpec, Spring, col, el, oklch, row, text};

use crate::{CANVAS_COUNT, HEIGHT, WIDTH};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HandoverTrigger { None, Rotate, Blur }

pub(crate) struct ShellState { pub(crate) hovered: usize, pub(crate) trigger: HandoverTrigger }

pub(crate) fn shell_view(s: &ShellState, _: &mut Cx<ShellState>) -> El {
    let bg = oklch(0.15, 0.01, 260.0);
    let card = oklch(0.20, 0.01, 260.0);
    let border = oklch(0.30, 0.01, 260.0);
    let accent = oklch(0.62, 0.16, 245.0);
    let muted = oklch(0.72, 0.01, 260.0);

    let titlebar = row().w_full().h(40.0).px(16.0).center_y().fill(card).border(1.0, border)
        .child(text("Desktop shell benchmark").color(Color::WHITE).grow(1.0))
        .child(text("sRGB blend").color(muted));

    let sidebar = col().w(260.0).h_full().padding(8.0).gap(4.0).fill(card).children((0..16).map(|i| {
        row().key(format!("side-{i}")).w_full().h(32.0).px(10.0).gap(8.0).center_y().radius(6.0)
            .fill(if i == s.hovered { accent } else { card })
            .child(el().size(12.0, 12.0).radius(6.0).fill(oklch(0.68, 0.14, (i * 23) as f32)))
            .child(text(format!("Workspace item {}", i + 1)).color(Color::WHITE).grow(1.0))
            .child(text(format!("{}m", 3 + i * 5)).color(muted))
    }));

    let cards = (0..6).map(|i| {
        col().key(format!("card-{i}")).w_full().padding(14.0).gap(6.0).radius(8.0)
            .fill(card).border(1.0, border)
            .child(text(format!("Message card {}", i + 1)).color(Color::WHITE))
            .child(text("A realistic desktop row with wrapped body copy, rounded cards, borders, and a shadowed composer bar.").color(muted).wrap())
    });
    let composer = row().w_full().h(52.0).px(16.0).center_y().radius(10.0)
        .fill(card).border(1.0, border).shadow(4.0, 14.0, Color::BLACK.alpha(0.35))
        .child(text("Ask anything...").color(muted).grow(1.0))
        .child(el().size(28.0, 28.0).radius(14.0).fill(accent));

    let mut main = col().grow(1.0).h_full().padding(20.0).gap(12.0).children(cards).child(composer);
    match s.trigger {
        HandoverTrigger::None => {}
        HandoverTrigger::Rotate => {
            main = main.child(
                el().key("needs-gpu-rotate").size(220.0, 48.0).radius(8.0).fill(accent).rotate(0.15)
                    .child(text("Rotated").color(Color::WHITE)),
            );
        }
        HandoverTrigger::Blur => {
            main = main.child(el().key("needs-gpu-blur").size(220.0, 48.0).radius(8.0).fill(accent.alpha(0.85)).blur(8.0));
        }
    }

    col().w_full().h_full().fill(bg).child(titlebar).child(row().w_full().grow(1.0).child(sidebar).child(main))
}

pub(crate) struct ScrollState { pub(crate) backdrop_blur: bool }

pub(crate) fn scroll_view(s: &ScrollState, _: &mut Cx<ScrollState>) -> El {
    let rows = (0..200).map(|i| {
        row().w_full().h(52.0).px(16.0).gap(12.0).center_y().border(1.0, oklch(0.24, 0.01, 260.0))
            .child(el().size(32.0, 32.0).radius(8.0).fill(oklch(0.66, 0.16, ((i * 37) % 360) as f32)))
            .child(col().grow(1.0).gap(2.0)
                .child(text(format!("Timeline item #{}", i + 1)).color(Color::WHITE))
                .child(text("Secondary metadata line for scroll benchmark").color(oklch(0.70, 0.01, 260.0))))
            .child(text(format!("{:02}:{:02}", (i / 60) % 24, i % 60)).color(oklch(0.62, 0.01, 260.0)))
    });
    let list = col().key("scroll-list").w_full().h_full()
        .scroll(ScrollSpec { stick_bottom: false }).child(col().w_full().children(rows));
    let root = el().w_full().h_full().fill(oklch(0.14, 0.01, 260.0)).child(list);
    if s.backdrop_blur {
        let bar = el().pin(Some(0.0), None, Some(0.0), Some(0.0)).h(60.0)
            .fill(oklch(0.20, 0.02, 260.0).alpha(0.6)).backdrop_blur(20.0);
        root.child(bar)
    } else {
        root
    }
}

pub(crate) struct SpringState { pub(crate) phase: usize }

pub(crate) fn spring_view(s: &SpringState, _: &mut Cx<SpringState>) -> El {
    let spring = Spring::new(0.45, 0.15);
    let flipped = s.phase % 2 == 1;
    let rows = (0..4).map(|r| {
        row().w_full().grow(1.0).gap(12.0).children((0..6).map(|c| {
            let idx = r * 6 + c;
            let dx = if flipped { 18.0 } else { -18.0 } * if idx % 2 == 0 { 1.0 } else { -1.0 };
            let dy = if flipped { 12.0 } else { -12.0 } * if r % 2 == 0 { 1.0 } else { -1.0 };
            let hue = ((idx * 15 + if flipped { 90 } else { 0 }) % 360) as f32;
            col().key(format!("tile-{idx}")).grow(1.0).h_full().padding(12.0).gap(6.0).radius(10.0)
                .fill(oklch(0.28, 0.07, hue)).border(1.0, oklch(0.45, 0.10, hue))
                .offset(dx, dy).motion(spring)
                .child(text(format!("Card {}", idx + 1)).color(Color::WHITE))
                .child(text("Full-window spring").color(oklch(0.82, 0.02, hue)))
        }))
    });
    col().w_full().h_full().padding(20.0).gap(12.0).fill(oklch(0.13, 0.01, 260.0)).children(rows)
}

pub(crate) fn canvas_instances(frame: usize) -> Vec<Instance> {
    let cols = 125usize;
    let rows = CANVAS_COUNT / cols;
    let (cell_w, cell_h) = (WIDTH as f32 / cols as f32, HEIGHT as f32 / rows as f32);
    let shift = (frame % 7) as f32;
    let mut out = Vec::with_capacity(CANVAS_COUNT);
    for r in 0..rows {
        for c in 0..cols {
            let idx = r * cols + c;
            let x = c as f32 * cell_w + (shift * 0.5) - 1.5;
            let y = r as f32 * cell_h + ((frame + idx) % 3) as f32 * 0.5;
            let t = ((idx + frame * 11) % 256) as f32 / 255.0;
            out.push(Instance {
                rect: [x, y, (cell_w - 1.5).max(2.0), (cell_h - 1.5).max(2.0)],
                fill: [0.2 + 0.6 * t, 0.35 + 0.4 * (1.0 - t), 0.75, 1.0],
                radii: [2.0; 4],
                clip: NO_CLIP,
                ..Zeroable::zeroed()
            });
        }
    }
    out
}

