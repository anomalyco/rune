//! The settings window's content: its root view and the two font pickers.

use rune::tok::{self, space};
use rune::{Color, ColorScheme, Cx, El, ScrollSpec, WindowBackdrop, col, row};

use crate::chrome::{modal_sheet, sheet_button, titlebar};
use crate::controls::{backdrop_row, section, segmented, setting_row, speed_control, swatches, toggle_row};
use crate::{DEFAULT_FONT_ID, Paint, Settings, speed_of, toggle_launch_at_login};

pub(crate) fn view(s: &Settings, cx: &mut Cx<Settings>) -> El {
    let dark = match s.appearance {
        ColorScheme::System => cx.system_dark(),
        ColorScheme::Light => false,
        ColorScheme::Dark => true,
    };
    cx.reduced_motion(s.reduce_motion);
    cx.time_scale(speed_of(s.speed));
    let p = Paint { t: tok::theme(dark), accent: tok::accent(s.accent, dark), hair: 1.0 / cx.env().scale };
    let t = p.t;
    let mut k = rune_kit::Kit::neutral(dark);
    k.c.bg_accent = p.accent;
    k.c.border_focus = p.accent;
    let mut overlays = Vec::new();
    let sans_control = font_picker(
        &k,
        &mut overlays,
        "sans-font",
        "Interface font",
        "Default (Inter)",
        s.sans_font.as_deref(),
        &s.sans_picker,
        false,
        |s| &mut s.sans_picker,
        |s, chosen, tx| {
            s.sans_font = (chosen != DEFAULT_FONT_ID).then(|| chosen.to_owned());
            s.apply_fonts(tx);
        },
    );
    let mono_control = font_picker(
        &k,
        &mut overlays,
        "mono-font",
        "Monospace font",
        "Default (System)",
        s.mono_font.as_deref(),
        &s.mono_picker,
        true,
        |s| &mut s.mono_picker,
        |s, chosen, tx| {
            s.mono_font = (chosen != DEFAULT_FONT_ID).then(|| chosen.to_owned());
            s.apply_fonts(tx);
        },
    );

    let active_backdrop = cx.window_backdrop();
    let blur_supported = cx.window_backdrop_supported(WindowBackdrop::Blur);
    let window_bg = match active_backdrop {
        WindowBackdrop::Blur => t.bg.alpha(0.75),
        b if b.is_active() => Color::TRANSPARENT,
        _ => t.bg,
    };
    let mut appearance_rows = vec![
        setting_row(p, "theme", "Theme", None, segmented(p, s.appearance)),
        setting_row(p, "accent", "Accent colour", None, swatches(p, s.accent, dark)),
    ];
    if s.backdrop_enabled || active_backdrop.is_active() {
        appearance_rows.push(backdrop_row(p, s.backdrop, active_backdrop, blur_supported));
    }

    let window = col()
        .key("window")
        .role("window")
        .fill(window_bg)
        .child(titlebar(p, cx.chrome_insets(), cx.is_maximized(), cx.is_full_screen()))
        .child(
            col()
                .key("content")
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .px(space::S6)
                .pt(space::S1)
                .pb(space::S6)
                .gap(space::S6)
                .clip_fade(0.0, space::S1, 0.0, space::S6)
                .child(section(p, "appearance", "Appearance", appearance_rows))
                .child(section(
                    p,
                    "general",
                    "General",
                    [
                        toggle_row(
                            p,
                            "login",
                            if s.login_item_status == Some(rune::LoginItemStatus::RequiresApproval) {
                                "Launch at login (needs approval in System Settings)"
                            } else {
                                "Launch at login"
                            },
                            s.launch_at_login,
                            toggle_launch_at_login,
                        ),
                        toggle_row(p, "menubar", "Show in menu bar", s.menu_bar, |s| s.menu_bar = !s.menu_bar),
                        toggle_row(p, "sounds", "Play sounds", s.sounds, |s| s.sounds = !s.sounds),
                    ],
                ))
                .child(section(
                    p,
                    "motion",
                    "Motion",
                    [
                        setting_row(p, "speed", "Animation speed", None, speed_control(p, dark, s.speed)),
                        toggle_row(p, "reduce", "Reduce motion", s.reduce_motion, |s| {
                            s.reduce_motion = !s.reduce_motion
                        }),
                    ],
                ))
                .child(section(
                    p,
                    "fonts",
                    "Fonts",
                    [
                        setting_row(p, "sans-font-row", "Interface font", None, sans_control),
                        setting_row(p, "mono-font-row", "Monospace font", None, mono_control),
                    ],
                )),
        )
        .children(s.about_open.then(|| modal_sheet(
            p,
            "about-dialog",
            "About Settings",
            "Custom macOS app-menu About item (MenuItem::about), replacing AppKit's standard About panel.",
            row().key("actions").justify_end().child(sheet_button(p, "about-done", "Done", true, |s, _| s.about_open = false)),
            |s| s.about_open = false,
        )))
        .children(s.quit_confirm.then(|| modal_sheet(
            p,
            "quit-dialog",
            "Quit Settings?",
            "⌘Q is claimed by this app's Close Settings menu item; the built-in Quit item yields its shortcut.",
            row().key("actions").justify_end().gap(space::S2)
                .child(sheet_button(p, "quit-cancel", "Cancel", false, |s, _| s.quit_confirm = false))
                .child(sheet_button(p, "quit-confirm", "Quit", true, |_, tx| tx.quit())),
            |s| s.quit_confirm = false,
        )));

    rune_kit::root(window, overlays)
}

#[allow(clippy::too_many_arguments)]
fn font_picker(
    k: &rune_kit::Kit,
    overlays: &mut Vec<El>,
    key: &'static str,
    label: &'static str,
    default_label: &'static str,
    current: Option<&str>,
    state: &rune_kit::ComboboxState,
    mono_only: bool,
    access: fn(&mut Settings) -> &mut rune_kit::ComboboxState,
    choose: fn(&mut Settings, &str, &mut rune::Tx),
) -> El {
    let current_id = current.unwrap_or(DEFAULT_FONT_ID);
    // Avoid enumerating system fonts during first-frame launch; query lazily once opened.
    let options = if state.is_open() {
        let mut opts = Vec::new();
        opts.push(rune_kit::ComboboxOption::new(DEFAULT_FONT_ID, default_label));
        for fam in rune::text::installed_families() {
            if mono_only && !fam.monospace() {
                continue;
            }
            let mut opt = rune_kit::ComboboxOption::new(fam.name(), fam.name());
            let n = fam.weights().len();
            let weights = if n == 1 { "1 weight".to_owned() } else { format!("{n} weights") };
            opt.detail = if !mono_only && fam.monospace() {
                format!("Mono · {weights}")
            } else {
                weights
            };
            opts.push(opt);
        }
        opts
    } else {
        vec![rune_kit::ComboboxOption::new(current_id, current.unwrap_or(default_label))]
    };
    rune_kit::Combobox::new(key, state, &options, access)
        .label(label)
        .current(Some(current_id))
        .placeholder(default_label)
        .search_placeholder("Search installed fonts…")
        .width(220.0)
        .placement(rune_kit::Placement::TopEnd)
        .on_choose(choose)
        .build(k, overlays)
}

