//! The settings window's rows, switches, segmented controls and backdrop picker.

use rune::tok::{self, motion, radius, space, type_};
use rune::{Align, Color, ColorScheme, El, MenuItem, Spring, Tx, WindowBackdrop, col, el, row, text};

use crate::{Paint, Settings, apply_color_scheme, speed_of};

pub(crate) fn section(p: Paint, key: &str, title: &str, rows: impl IntoIterator<Item = El>) -> El {
    let rows: Vec<El> = rows.into_iter().collect();
    let count = rows.len();
    let mut card = col()
        .key("card")
        .padding(space::S1)
        .fill(p.t.card)
        .radius(radius::LG)
        .border(p.hair, p.t.card_border)
        .shadow(1.0, 2.0, p.t.shadow)
        .shadow(8.0, 24.0, p.t.shadow_soft);
    for (i, r) in rows.into_iter().enumerate() {
        card = card.child(r);
        if i + 1 < count {
            card = card.child(el().key(format!("sep{i}")).h(p.hair).ml(space::S3).mr(space::S3).fill(p.t.separator).a11y_hidden());
        }
    }
    col()
        .key(key)
        .gap(space::S2)
        .child(text(title).key("header").font(type_::SECTION).color(p.t.text_secondary).ml(space::S3))
        .child(card)
}

pub(crate) fn setting_row(p: Paint, key: &str, label: &str, on_press: Option<fn(&mut Settings)>, control: El) -> El {
    let mut r = row()
        .key(key)
        .h(44.0)
        .px(space::S3)
        .center_y()
        .justify_between()
        .radius(radius::MD)
        .label(label)
        .child(text(label).key("label").font(type_::BODY).color(p.t.text).a11y_hidden())
        .child(control);
    if let Some(f) = on_press {
        r = r.hover(p.t.hover).press(p.t.press).focusable(true).on_press(f);
    }
    r
}

pub(crate) fn toggle_row(p: Paint, key: &str, label: &str, on: bool, flip: fn(&mut Settings)) -> El {
    setting_row(p, key, label, Some(flip), toggle(p, on).a11y_hidden()).role("switch").checked(on)
}

fn toggle(p: Paint, on: bool) -> El {
    let (w, h, k) = (38.0, 22.0, 18.0);
    let inset = (h - k) / 2.0;
    el().key("switch")
        .role("switch")
        .size(w, h)
        .radius(h / 2.0)
        .fill(if on { p.accent } else { p.t.control_off })
        .motion(motion::SNAPPY)
        .child(
            el().key("knob")
                .size(k, k)
                .absolute(if on { w - k - inset } else { inset }, inset)
                .radius(k / 2.0)
                .fill(p.t.knob)
                .shadow(1.0, 3.0, p.t.knob_shadow)
                .shadow(0.0, 0.5, p.t.edge),
        )
}

pub(crate) const APPEARANCES: [(ColorScheme, &str); 3] =
    [(ColorScheme::System, "System"), (ColorScheme::Light, "Light"), (ColorScheme::Dark, "Dark")];

pub(crate) fn segmented(p: Paint, current: ColorScheme) -> El {
    let (w, h, pad) = (205.0, 28.0, 2.0);
    let seg = (w - 2.0 * pad) / 3.0;
    let idx = APPEARANCES.iter().position(|(a, _)| *a == current).unwrap_or(0);
    let mut segs = row().key("segments");
    for (i, (a, name)) in APPEARANCES.into_iter().enumerate() {
        let selected = i == idx;
        segs = segs.child(
            el().key(name)
                .role("segment")
                .label(name)
                .checked(selected)
                .focusable(true)
                .size(seg, h - 2.0 * pad)
                .center()
                .radius(radius::SM)
                .hover(if selected { Color::TRANSPARENT } else { p.t.hover })
                .on_press(move |s: &mut Settings, tx: &mut Tx| {
                    apply_color_scheme(s, a, tx);
                })
                .child(
                    text(name)
                        .key("label")
                        .font(type_::LABEL)
                        .color(if selected { p.t.text } else { p.t.text_secondary })
                        .a11y_hidden(),
                ),
        );
    }
    el().key("segmented")
        .role("segmented")
        .size(w, h)
        .padding(pad)
        .radius(radius::MD)
        .fill(p.t.control_track)
        .motion(motion::SNAPPY)
        .child(
            el().key("indicator")
                .size(seg, h - 2.0 * pad)
                .absolute(pad + idx as f32 * seg, pad)
                .radius(radius::SM)
                .fill(p.t.indicator)
                .shadow(1.0, 3.0, p.t.shadow)
                .shadow(0.0, 0.5, p.t.edge)
                .lead(motion::LEAD, motion::DEFAULT)
                .a11y_hidden(),
        )
        .child(segs)
}

pub(crate) fn swatches(p: Paint, current: usize, dark: bool) -> El {
    let (d, gap, ring_w) = (18.0, 12.0, 2.0);
    let ring = d + 2.0 * (ring_w + 2.0);
    let mut r = row().key("swatches").role("radiogroup").label("Accent colour").gap(gap).motion(motion::SNAPPY);
    r = r.child(
        el().key("ring")
            .size(ring, ring)
            .absolute(current as f32 * (d + gap) - (ring - d) / 2.0, -(ring - d) / 2.0)
            .radius(ring / 2.0)
            .border(ring_w, p.accent)
            .lead(Spring::new(0.22, 0.0), Spring::new(0.28, 0.0))
            .a11y_hidden(),
    );
    for i in 0..6 {
        r = r.child(
            el().key(tok::ACCENT_NAMES[i])
                .role("radio")
                .label(tok::ACCENT_NAMES[i])
                .checked(i == current)
                .focusable(true)
                .size(d, d)
                .radius(d / 2.0)
                .fill(tok::accent(i, dark))
                .border(p.hair, Color::BLACK.alpha(if dark { 0.0 } else { 0.08 }))
                .on_press(move |s: &mut Settings| s.accent = i),
        );
    }
    r
}

pub(crate) fn speed_control(p: Paint, dark: bool, v: f32) -> El {
    let mut k = rune_kit::Kit::neutral(dark);
    k.c.bg_accent = p.accent;
    k.c.border_focus = p.accent;
    row()
        .key("speed-control")
        .gap(space::S3)
        .center_y()
        .child(
            rune_kit::Slider::new("slider", v)
                .range(0.0..=1.0)
                .label("Animation speed")
                .hide_label()
                .value_text(format!("{:.2}×", speed_of(v)))
                .width(180.0)
                .on_change(|s: &mut Settings, v, _| s.speed = v)
                .build(&k),
        )
        .child(
            text(format!("{:.2}×", speed_of(v)))
                .key("value")
                .w(40.0)
                .font(type_::MONO_CAPTION)
                .color(p.t.text_secondary)
                .align(Align::End)
                .a11y_hidden(),
        )
}

pub(crate) fn accent_title(name: &str) -> String {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(name.len());
    if first.is_ascii() {
        out.push(first.to_ascii_uppercase());
    } else {
        out.extend(first.to_uppercase());
    }
    out.push_str(chars.as_str());
    out
}

pub(crate) fn native_menu_items() -> Vec<MenuItem<Settings>> {
    let appearance_items = APPEARANCES.into_iter().map(|(appearance, name)| {
        MenuItem::with_action(name, move |s: &mut Settings, tx| {
            apply_color_scheme(s, appearance, tx);
        })
        .id({
            // One exact-size buffer folded in place; the prefix is lowercase already.
            let mut id = ["appearance-", name].concat();
            id.make_ascii_lowercase();
            id
        })
    });

    let accent_items = tok::ACCENT_NAMES.iter().enumerate().map(|(index, &name)| {
        MenuItem::with_action(accent_title(name), move |s: &mut Settings, _| {
            s.accent = index;
        })
        .id(format!("accent-{name}"))
    });

    let speed_presets: [(&str, &str, f32); 3] = [
        ("speed-slow", "0.5× (Slow)", 0.0),
        ("speed-normal", "1.0× (Normal)", 0.5),
        ("speed-fast", "2.0× (Fast)", 1.0),
    ];
    let speed_items = speed_presets.into_iter().map(|(id, title, value)| {
        MenuItem::with_action(title, move |s: &mut Settings, _| {
            s.speed = value;
        })
        .id(id)
    });

    let mut appearance_children: Vec<MenuItem<Settings>> = appearance_items.collect();
    appearance_children.push(MenuItem::separator());
    appearance_children.push(MenuItem::submenu("Accent Colour", accent_items).id("accent-submenu"));

    vec![
        MenuItem::about("About Settings", |s: &mut Settings, _| {
            s.quit_confirm = false;
            s.about_open = true;
        })
        .id("about"),
        MenuItem::new("Close Settings…", |s: &mut Settings, tx| {
            if s.quit_confirm {
                tx.quit();
            } else {
                s.about_open = false;
                s.quit_confirm = true;
            }
        })
        .id("close-settings")
        .key_equivalent("cmd+q".parse().expect("valid cmd+q shortcut")),
        MenuItem::submenu("Appearance", appearance_children)
            .id("appearance-submenu")
            .menu("View"),
        MenuItem::submenu("Animation Speed", speed_items)
            .id("speed-submenu")
            .menu("View"),
    ]
}

const BACKDROPS: [(WindowBackdrop, &str); 5] = [
    (WindowBackdrop::None, "None"),
    (WindowBackdrop::Blur, "Blur"),
    (WindowBackdrop::Mica, "Mica"),
    (WindowBackdrop::MicaAlt, "Mica Alt"),
    (WindowBackdrop::Acrylic, "Acrylic"),
];

fn backdrop_name(backdrop: WindowBackdrop) -> &'static str {
    BACKDROPS.iter().find_map(|&(b, name)| (b == backdrop).then_some(name)).unwrap_or("None")
}

pub(crate) fn backdrop_row(p: Paint, requested: WindowBackdrop, active: WindowBackdrop, blur_supported: bool) -> El {
    let status = if active.is_active() {
        format!("Active: {}", backdrop_name(active))
    } else if blur_supported {
        "Blur supported".to_owned()
    } else {
        "Inactive".to_owned()
    };
    let (w, h, pad) = (314.0, 28.0, 2.0);
    let seg = (w - 2.0 * pad) / BACKDROPS.len() as f32;
    let idx = BACKDROPS.iter().position(|(b, _)| *b == requested).unwrap_or(0);
    let mut segs = row().key("backdrop-segments");
    for (i, (b, name)) in BACKDROPS.into_iter().enumerate() {
        let selected = i == idx;
        segs = segs.child(
            el().key(format!("backdrop-{name}"))
                .role("segment")
                .label(format!("Backdrop {name}"))
                .checked(selected)
                .focusable(true)
                .size(seg, h - 2.0 * pad)
                .center()
                .radius(radius::SM)
                .hover(if selected { Color::TRANSPARENT } else { p.t.hover })
                .on_press(move |s: &mut Settings, tx: &mut Tx| {
                    s.backdrop = b;
                    tx.set_window_backdrop(b);
                })
                .child(
                    text(name)
                        .key("label")
                        .font(type_::LABEL)
                        .color(if selected { p.t.text } else { p.t.text_secondary })
                        .a11y_hidden(),
                ),
        );
    }
    let switcher = el()
        .key("backdrop-segmented")
        .role("segmented")
        .size(w, h)
        .padding(pad)
        .radius(radius::MD)
        .fill(p.t.control_track)
        .motion(motion::SNAPPY)
        .child(
            el().key("indicator")
                .size(seg, h - 2.0 * pad)
                .absolute(pad + idx as f32 * seg, pad)
                .radius(radius::SM)
                .fill(p.t.indicator)
                .shadow(1.0, 3.0, p.t.shadow)
                .shadow(0.0, 0.5, p.t.edge)
                .lead(motion::LEAD, motion::DEFAULT)
                .a11y_hidden(),
        )
        .child(segs);
    let badge = el()
        .key("backdrop-status")
        .role("status")
        .label(format!("Window backdrop: {status}"))
        .h(22.0)
        .px(space::S2)
        .center()
        .radius(radius::SM)
        .fill(if active.is_active() { p.accent.alpha(0.16) } else { p.t.control_track })
        .child(
            text(status)
                .key("label")
                .font(type_::LABEL)
                .color(if active.is_active() { p.accent } else { p.t.text_secondary })
                .a11y_hidden(),
        );
    setting_row(
        p,
        "backdrop-row",
        "Backdrop",
        None,
        row().key("backdrop-controls").center_y().gap(space::S2).child(badge).child(switcher),
    )
}

