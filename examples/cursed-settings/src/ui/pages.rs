use rune::{El, Spring, Transition, Tx, col, el, icon, row};
use rune_kit::{Badge, BadgeVariant, Button, ControlSize, Kit, SegmentedControl, Select, TextInput};
use rune_theme_opencode::icons as oc;

use super::{app_tile, header, hx, item, mat, mk, muted, node, section, setting, slider, tap, toggle_row};
use crate::{APPEARANCES, Cursed, HAPTICS, Page};

pub(super) fn content(s: &Cursed, k: &Kit, hair: f32) -> El {
    let page = match s.page {
        Page::General => general(s, k, hair),
        Page::Appearance => appearance(s, k, hair),
        Page::Network => network(s, k, hair),
        Page::Security => security(s, k, hair),
        Page::Accessibility => accessibility(s, k, hair),
        Page::Developer => developer(s, k, hair),
    };
    col().key("content").grow(1.0).h_full().fill(k.c.bg_base).child(
        page.key(format!("page-{}", s.page.id()))
            .w_full()
            .px(40.0)
            .pt(32.0)
            .gap(24.0)
            .transition(Transition::asymmetric(Transition::opacity(), Transition::identity()))
            .opacity_motion(Spring::new(0.18, 0.0)),
    )
}

fn general(s: &Cursed, k: &Kit, hair: f32) -> El {
    let p = &s.p;
    let mut layer = Vec::new();
    col()
        .child(header(k, "General", "Startup, search and updates."))
        .child(section(
            k,
            hair,
            "startup",
            "Startup",
            None,
            0,
            vec![
                toggle_row(k, "login", "Launch at login", "Open OpenCode when you log in.", p.launch_at_login, |s| {
                    s.p.launch_at_login = !s.p.launch_at_login
                }),
                toggle_row(k, "fast", "Lightning-fast startup", "Skip the splash screen and open instantly.", p.fast_startup, |s| {
                    s.p.fast_startup = !s.p.fast_startup
                }),
            ],
        ))
        .child(section(
            k,
            hair,
            "search",
            "Search",
            None,
            0,
            vec![
                toggle_row(k, "spotlight", "Show in Spotlight", "Let Spotlight find your sessions and settings.", p.spotlight, |s| {
                    s.p.spotlight = !s.p.spotlight
                }),
                setting(
                    k,
                    "language",
                    "Language",
                    "Used for menus and messages.",
                    Select::new("lang", &["English"]).label("Language").current(Some("English")).build(k, &mut layer),
                ),
            ],
        ))
        .child(section(
            k,
            hair,
            "updates",
            "Updates",
            None,
            0,
            vec![toggle_row(k, "updates", "Automatic updates", "Download and install updates in the background.", p.auto_update, |s| {
                s.p.auto_update = !s.p.auto_update
            })],
        ))
}

fn appearance(s: &Cursed, k: &Kit, hair: f32) -> El {
    let p = &s.p;
    col()
        .child(header(k, "Appearance", "How OpenCode looks."))
        .child(section(
            k,
            hair,
            "theme",
            "Theme",
            None,
            0,
            vec![
                setting(
                    k,
                    "mode",
                    "Appearance",
                    "Match the system, or pick one.",
                    SegmentedControl::new(&APPEARANCES, Some(p.appearance))
                        .width(Some(204.0))
                        .on_pick(|s: &mut Cursed, i: usize, tx: &mut Tx| {
                            s.p.appearance = i;
                            s.taps += 1;
                            tx.color_motion(Spring::new(0.4, 0.0));
                        })
                        .build(k)
                        .key("mode-control")
                        .mark(mk(mat::CONTROL, 0)),
                ),
                setting(k, "brightness", "Brightness", "How bright the window is.", slider(k, p.brightness)),
            ],
        ))
        .child(section(
            k,
            hair,
            "text",
            "Text",
            None,
            0,
            vec![
                setting(k, "size", "Text size", "Used across the app.", Select::new("size", &["13 pt"]).label("Text size").current(Some("13 pt")).build(k, &mut Vec::new())),
                setting(k, "font", "Code font", "Used in diffs and the terminal.", Select::new("font", &["IBM Plex Mono"]).label("Code font").current(Some("IBM Plex Mono")).build(k, &mut Vec::new())),
            ],
        ))
}

fn network(s: &Cursed, k: &Kit, hair: f32) -> El {
    let p = &s.p;
    let allow = |key: &str, letter: &str, col_: u32, name: &str| {
        item(k, key, app_tile("tile", letter, hx(col_)), name, muted(k, "state", "Allow incoming connections"))
    };
    col()
        .child(header(k, "Network", "Firewall and addresses."))
        .child(section(
            k,
            hair,
            "firewall",
            "Firewall",
            None,
            0,
            vec![toggle_row(k, "firewall", "Firewall", "Block incoming connections from unknown apps.", p.firewall, |s| {
                s.p.firewall = !s.p.firewall
            })],
        ))
        .child(section(
            k,
            hair,
            "allowed",
            "Allowed apps",
            None,
            crate::ui::node::ALLOWED,
            vec![
                allow("opencode", "O", 0x1d1d1f, "OpenCode"),
                allow("rune", "R", 0x6d4aff, "Rune"),
                allow("display", "S", 0x2f80ed, "Studio Display Updater"),
            ],
        ))
        .child(section(
            k,
            hair,
            "address",
            "Address",
            None,
            0,
            vec![
                toggle_row(k, "static", "Static IP", "Use a fixed address instead of DHCP.", p.static_ip, |s| s.p.static_ip = !s.p.static_ip),
                setting(
                    k,
                    "ip",
                    "IP address",
                    "This Mac's address on the local network.",
                    TextInput::new(&s.ip)
                        .label("IP address")
                        .width(Some(168.0))
                        .disabled(!p.static_ip)
                        .on_edit(|s: &mut Cursed| &mut s.ip)
                        .build(k)
                        .key("ip-field")
                        .mark(mk(mat::CONTROL, node::IP)),
                ),
            ],
        ))
}

fn security(s: &Cursed, k: &Kit, hair: f32) -> El {
    let p = &s.p;
    let door = |key: &str, name: &str, state: &str| {
        item(
            k,
            key,
            el().key("dot").size(8.0, 8.0).radius(4.0).fill(k.c.success.icon).ml(7.0).mr(7.0),
            name,
            Badge::new(state).variant(BadgeVariant::Subtle).build(k),
        )
    };
    col()
        .child(header(k, "Security", "Locks, passwords and the perimeter."))
        .child(section(
            k,
            hair,
            "protection",
            "Protection",
            None,
            0,
            vec![
                toggle_row(k, "fence", "Electric fence", "Protect the perimeter of your network.", p.fence, |s| s.p.fence = !s.p.fence),
                toggle_row(k, "sleep", "Require password after sleep", "Ask for your password when the display wakes.", p.lock_on_sleep, |s| {
                    s.p.lock_on_sleep = !s.p.lock_on_sleep
                }),
            ],
        ))
        .child(section(
            k,
            hair,
            "perimeter",
            "Perimeter",
            None,
            node::PERIMETER,
            vec![
                door("front", "Front door", "Locked"),
                door("back", "Back door", "Locked"),
                door("ssh", "Port 22", "Closed"),
                door("server", "Port 4096", "OpenCode only"),
            ],
        ))
}

fn accessibility(s: &Cursed, k: &Kit, hair: f32) -> El {
    let p = &s.p;
    col()
        .child(header(k, "Accessibility", "Display, motion and feedback."))
        .child(section(
            k,
            hair,
            "display",
            "Display",
            None,
            0,
            vec![
                toggle_row(k, "contrast", "Increase contrast", "Make edges and text stand out more.", p.contrast, |s| s.p.contrast = !s.p.contrast),
                toggle_row(k, "transparency", "Reduce transparency", "Make glass surfaces solid.", p.reduce_transparency, |s| {
                    s.p.reduce_transparency = !s.p.reduce_transparency
                }),
            ],
        ))
        .child(section(
            k,
            hair,
            "motion",
            "Motion",
            None,
            0,
            vec![toggle_row(k, "reduce", "Reduce motion", "Calmer, shorter animations.", p.reduce_motion, |s| {
                s.p.reduce_motion = !s.p.reduce_motion
            })],
        ))
        .child(section(
            k,
            hair,
            "feedback",
            "Feedback",
            None,
            0,
            vec![setting(
                k,
                "haptics",
                "Haptic feedback",
                "How strongly clicks are felt.",
                SegmentedControl::new(&HAPTICS, Some(p.haptics))
                    .width(Some(204.0))
                    .on_pick(|s: &mut Cursed, i: usize, _: &mut Tx| {
                        s.p.haptics = i;
                        s.taps += 1;
                    })
                    .build(k)
                    .key("haptics-control")
                    .mark(mk(mat::CONTROL, 0)),
            )],
        ))
}

fn developer(s: &Cursed, k: &Kit, hair: f32) -> El {
    let p = &s.p;
    let c = &k.c;
    let mut reload = Button::new("Reload now").on_press(tap(|_: &mut Cursed| {})).build(k).key("reload-btn").mark(mk(mat::CONTROL, node::RELOAD));
    if p.hot_reload {
        reload = reload.fill(hx(0xd8401a)).motion(Spring::new(1.6, 0.0));
    } else {
        reload = reload.motion(Spring::new(2.0, 0.0));
    }
    let size = |key: &str, name: &str, v: &str| item(k, key, icon(&oc::FOLDER, 16.0).key("icon").color(c.icon_muted).ml(3.0).mr(3.0), name, muted(k, "size", v));
    let rows = if p.flushed {
        vec![row().key("empty").w_full().h(44.0).center_y().child(muted(k, "label", "Nothing cached."))]
    } else {
        vec![
            size("shaders", "Shader cache", "1.2 GB"),
            size("thumbs", "Thumbnails", "640 MB"),
            size("snapshots", "Session snapshots", "512 MB"),
        ]
    };
    let flush = Button::new("Flush cache")
        .control_size(ControlSize::Regular)
        .disabled(p.flushed || s.flush_t0.is_some())
        .on_press(tap(|s: &mut Cursed| s.flush_requested = true))
        .build(k)
        .key("flush-btn")
        .mark(mk(mat::CONTROL, 0));
    col()
        .child(header(k, "Developer", "Builds, reloads and caches."))
        .child(section(
            k,
            hair,
            "reloading",
            "Reloading",
            None,
            0,
            vec![
                toggle_row(k, "hot", "Hot reload", "Reload the app when files change.", p.hot_reload, |s| s.p.hot_reload = !s.p.hot_reload),
                setting(k, "reload", "Reload renderer", "Rebuild shaders and reload the window.", reload),
            ],
        ))
        .child(section(
            k,
            hair,
            "cache",
            if p.flushed { "Cache · Zero KB" } else { "Cache · 2.4 GB" },
            Some(flush),
            node::CACHE,
            rows,
        ))
}
