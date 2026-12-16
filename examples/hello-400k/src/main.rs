//! Minimal GPU-rendered Rune app targeting the lean release profile (`<= 400 KiB` goal):
//! native window, direct GPU swapchain, `text-system` anti-aliased text, `rune-layout` flexbox,
//! pointer hover/focus/click, and a `motion::SNAPPY` spring toggle.
//!
//! Build lean: `./scripts/build-release-lean.sh -p hello-400k`

#![forbid(unsafe_code)]
#![cfg_attr(windows, windows_subsystem = "windows")]

use rune::tok::{self, motion, type_};
use rune::{AppSpec, Cx, El, col, el, row, text};

#[derive(Default)]
struct State {
    on: bool,
    clicks: u32,
}

fn format_count(mut n: u32, buf: &mut [u8; 20]) -> &str {
    let prefix = b"Clicks: ";
    buf[..prefix.len()].copy_from_slice(prefix);
    let mut digits = [0u8; 10];
    let mut len = 0;
    loop {
        digits[len] = b'0' + (n % 10) as u8;
        len += 1;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    for (i, d) in digits[..len].iter().rev().enumerate() {
        buf[prefix.len() + i] = *d;
    }
    std::str::from_utf8(&buf[..prefix.len() + len]).unwrap_or("Clicks: 0")
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let t = tok::theme(true);
    let accent = tok::accent(0, true);

    let title = text(if s.on { "Hello, Rune" } else { "Hello, world" })
        .font(type_::TITLE)
        .color(t.text);

    let knob = el()
        .key("knob")
        .size(18.0, 18.0)
        .radius(9.0)
        .fill(t.knob)
        .shadow(1.0, 4.0, t.shadow)
        .absolute(if s.on { 20.0 } else { 2.0 }, 2.0)
        .motion(motion::SNAPPY);

    let switch = el()
        .key("switch")
        .role("switch")
        .label("Greeting")
        .checked(s.on)
        .focusable(true)
        .size(40.0, 22.0)
        .radius(11.0)
        .fill(if s.on { accent } else { t.control_off })
        .hover(if s.on { accent } else { t.hover })
        .motion(motion::SNAPPY)
        .on_press(|s: &mut State| {
            s.on = !s.on;
            s.clicks = s.clicks.saturating_add(1);
        })
        .child(knob);

    let mut count_buf = [0u8; 20];
    let badge = row()
        .key("badge")
        .focusable(true)
        .px(12.0)
        .py(6.0)
        .radius(8.0)
        .fill(t.card)
        .border(1.0, t.card_border)
        .hover(t.hover)
        .on_press(|s: &mut State| s.clicks = s.clicks.saturating_add(1))
        .child(
            text(format_count(s.clicks, &mut count_buf))
                .font(type_::LABEL)
                .color(t.text_secondary),
        );

    col()
        .w_full()
        .h_full()
        .center()
        .gap(16.0)
        .fill(t.bg)
        .child(title)
        .child(row().center_y().gap(12.0).child(switch).child(badge))
}

fn main() {
    rune::run(AppSpec::new(
        "Hello 400K",
        (360.0, 220.0),
        State::default,
        view,
    ));
}
