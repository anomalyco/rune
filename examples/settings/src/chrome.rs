//! The settings window's title bar and the app-menu sheets.

use rune::tok::{radius, space, type_};
use rune::{Color, El, col, el, row, text};

use crate::{Paint, Settings};

pub(crate) fn titlebar(p: Paint, insets: rune::ChromeInsets, maximized: bool, full_screen: bool) -> El {
    let status = if full_screen {
        "Full screen"
    } else if maximized {
        "Maximized"
    } else {
        "Windowed"
    };
    let max_label = if maximized { "Restore" } else { "Maximize" };
    let fs_label = if full_screen { "Exit full screen" } else { "Full screen" };
    let leading = insets.leading.max(space::S3);
    let trailing = insets.trailing.max(space::S3);
    let state_pill = el()
        .key("window-state")
        .role("status")
        .label(format!("Window state: {status}"))
        .h(22.0)
        .px(space::S2)
        .center()
        .radius(radius::SM)
        .fill(if full_screen || maximized { p.accent.alpha(0.16) } else { p.t.control_track })
        .child(
            text(status)
                .key("label")
                .font(type_::LABEL)
                .color(if full_screen || maximized { p.accent } else { p.t.text_secondary })
                .a11y_hidden(),
        );
    let max_button = titlebar_button(p, "window-maximize", max_label, maximized, |_, tx| {
        tx.toggle_maximized();
    });
    let fs_button = titlebar_button(
        p,
        "window-full-screen",
        fs_label,
        full_screen,
        if full_screen {
            |_, tx| tx.set_full_screen(false)
        } else {
            |_, tx| tx.set_full_screen(true)
        },
    );
    row()
        .key("titlebar")
        .h(40.0)
        .w_full()
        .pl(leading)
        .pr(trailing)
        .center_y()
        .justify_between()
        .window_drag()
        .child(row().key("titlebar-left").center_y().gap(space::S2).child(state_pill))
        .child(text("Settings").key("title").font(type_::TITLE).color(p.t.text))
        .child(
            row()
                .key("titlebar-actions")
                .center_y()
                .gap(space::S1)
                .child(max_button)
                .child(fs_button),
        )
}

fn titlebar_button(
    p: Paint,
    key: &'static str,
    label: &'static str,
    active: bool,
    action: fn(&mut Settings, &mut rune::Tx),
) -> El {
    el().key(key)
        .role("button")
        .label(label)
        .checked(active)
        .focusable(true)
        .h(24.0)
        .px(space::S2)
        .center()
        .radius(radius::SM)
        .fill(if active { p.accent.alpha(0.18) } else { p.t.control_track })
        .hover(p.t.hover)
        .press(p.t.press)
        .on_press_tx(action)
        .child(
            text(label)
                .key("label")
                .font(type_::LABEL)
                .color(if active { p.accent } else { p.t.text })
                .a11y_hidden(),
        )
}

pub(crate) fn modal_sheet(
    p: Paint,
    key: &'static str,
    title: &'static str,
    body: &'static str,
    actions: El,
    dismiss: fn(&mut Settings),
) -> El {
    el().key("backdrop")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .center()
        .fill(Color::BLACK.alpha(0.32))
        .child(
            col().key(key)
                .role("dialog")
                .label(title)
                .modal(true, dismiss)
                .w(360.0)
                .padding(space::S6)
                .gap(space::S3)
                .fill(p.t.card)
                .radius(radius::LG)
                .border(p.hair, p.t.card_border)
                .shadow(8.0, 28.0, p.t.shadow)
                .child(text(title).key("title").font(type_::TITLE).color(p.t.text))
                .child(text(body).key("body").w_full().wrap().font(type_::BODY).color(p.t.text_secondary))
                .child(actions),
        )
}

pub(crate) fn sheet_button(
    p: Paint,
    key: &'static str,
    label: &'static str,
    primary: bool,
    action: fn(&mut Settings, &mut rune::Tx),
) -> El {
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .h(28.0)
        .px(space::S3)
        .center()
        .radius(radius::MD)
        .fill(if primary { p.accent } else { p.t.control_track })
        .hover(if primary { p.accent.alpha(0.88) } else { p.t.hover })
        .press(p.t.press)
        .on_press_tx(action)
        .child(text(label).key("label").font(type_::LABEL).color(if primary { Color::WHITE } else { p.t.text }).a11y_hidden())
}

