//! Each scene's canvas: its elements in canvas points, marked for the compositor.

use super::*;

pub(super) fn lamp(s: &Lab, p: &P) -> Vec<El> {
    let user = oklch(0.3, 0.045, 258.0);
    let user_hair = oklcha(1.0, 0.0, 0.0, 0.08);
    let card = |rc: Rect, c: Color, h: Color| r(rc).radius(16.0).fill(c).border(1.0, h).mark(mk(p.sc, mat::CARD, 0));
    let body = |x: f32, y: f32, ls: &[&str]| -> Vec<El> {
        ls.iter().enumerate().map(|(i, l)| label(x, y + i as f32 * 21.0, l, 14.0, 400.0, p.txt)).collect()
    };
    let mut v = vec![
        card(Rect::new(400.0, 20.0, 360.0, 64.0), user, user_hair),
        card(Rect::new(20.0, 106.0, 500.0, 150.0), p.card, p.hair),
        card(Rect::new(500.0, 280.0, 260.0, 44.0), user, user_hair),
        card(Rect::new(20.0, 348.0, 540.0, 160.0), p.card, p.hair),
    ];
    v.extend(body(418.0, 32.0, &["what if lighting effects. like you could", "put a light and it would raytrace…"]));
    v.extend(body(
        40.0,
        122.0,
        &[
            "Every Rune element is an analytic rounded rect, so the",
            "frame is already an exact distance field. A light can",
            "sphere-trace soft shadows straight through it.",
        ],
    ));
    for (i, chip) in ["Read shader.wgsl", "Edit lib.rs", "Run bench"].iter().enumerate() {
        let x = 40.0 + [0.0, 136.0, 236.0][i];
        let w = [124.0, 88.0, 84.0][i];
        v.push(bx(x, 212.0, w, 26.0).radius(13.0).fill(oklch(0.27, 0.008, 265.0)).border(1.0, p.hair).mark(mk(p.sc, mat::CHIP, 0)));
        v.push(label(x + 11.0, 217.0, chip, 12.0, 500.0, p.txt2));
    }
    v.extend(body(520.0, 292.0, &["MAKE THIS SOOO GOOOD"]));
    v.extend(body(40.0, 364.0, &["Lights are springs like everything else."]));
    v.push(bx(36.0, 396.0, 508.0, 96.0).radius(10.0).fill(oklch(0.195, 0.008, 265.0)).border(1.0, p.hair).mark(mk(p.sc, mat::ON_CARD, 0)));
    let code = oklch(0.8, 0.06, 200.0);
    for (i, l) in ["let lamp = Light::point(x, y, 40.0)", "    .color(WARM).intensity(2.6).radius(11.0);", "lights.render(&scene, &[lamp], target);"].iter().enumerate() {
        v.push(mono(54.0, 412.0 + i as f32 * 22.0, l, 12.5, code));
    }
    v.push(r(Rect::new(20.0, 532.0, 740.0, 56.0)).radius(18.0).fill(p.card).border(1.0, oklcha(1.0, 0.0, 0.0, 0.09)).mark(mk(p.sc, mat::COMPOSER, 0)));
    v.push(label(42.0, 550.0, "Ask anything…", 14.0, 400.0, p.txt3));
    v.push(circle([728.0, 560.0, 16.0]).fill(oklch(0.72, 0.15, 255.0)).mark(mk(p.sc, mat::BUTTON, 0)));
    v.push(bx(723.0, 559.0, 10.0, 2.0).radius(1.0).fill(oklch(0.2, 0.02, 255.0)).mark(mk(p.sc, 0, 0)));
    // The lamp's handle: a ring around the bulb, which the light draws itself.
    let held = matches!(s.grab, Some(Grab::Lamp(_)));
    v.push(
        circle([s.lamp[0], s.lamp[1], 15.0])
            .key("lamp")
            .border(1.0, oklcha(1.0, 0.0, 0.0, if held { 0.5 } else { 0.22 }))
            .mark(mk(p.sc, 0, node::LAMP))
            .motion(Spring::new(0.2, 0.0)),
    );
    v
}

pub(super) fn flashlight(p: &P) -> Vec<El> {
    let accent = oklch(0.7, 0.15, 255.0);
    let mut v = vec![
        label(20.0, 6.0, "Settings", 24.0, 600.0, p.txt),
        label(20.0, 42.0, "Appearance, sound and shortcuts", 13.0, 400.0, p.txt2),
    ];
    let rows: [(&str, &str, u8); 9] = [
        ("Appearance", "Dark", 2),
        ("Accent", "", 3),
        ("Reduce motion", "", 1),
        ("Sound effects", "", 0),
        ("Volume", "", 4),
        ("Push to talk", "⌥ Space", 2),
        ("Auto-update", "", 1),
        ("Crash reports", "", 0),
        ("Launch at login", "", 1),
    ];
    for g in 0..3 {
        let x = 20.0 + g as f32 * 253.0;
        let y = 84.0;
        v.push(bx(x, y, 233.0, 156.0).radius(14.0).fill(p.card).border(1.0, p.hair).mark(mk(p.sc, mat::CARD, 0)));
        for ri in 0..3 {
            let (name, value, kind) = rows[g * 3 + ri];
            let ry = y + ri as f32 * 52.0;
            if ri > 0 {
                v.push(bx(x + 14.0, ry, 205.0, 1.0).fill(p.hair).mark(mk(p.sc, 0, 0)));
            }
            v.push(label(x + 16.0, ry + 18.0, name, 13.0, 500.0, p.txt));
            let rx = x + 233.0 - 16.0;
            match kind {
                0 | 1 => {
                    let on = kind == 1;
                    v.push(bx(rx - 40.0, ry + 15.0, 40.0, 22.0).radius(11.0).fill(if on { accent } else { oklch(0.33, 0.006, 265.0) }).mark(mk(p.sc, mat::ON_CARD, 0)));
                    let kx = if on { rx - 20.0 } else { rx - 38.0 };
                    v.push(bx(kx, ry + 17.0, 18.0, 18.0).radius(9.0).fill(oklch(0.96, 0.0, 0.0)).mark(mk(p.sc, mat::SWITCH, 0)));
                }
                2 => {
                    let chars = if value.is_ascii() { value.len() } else { value.chars().count() };
                    let w = 14.0 + chars as f32 * 7.4;
                    v.push(bx(rx - w, ry + 13.0, w, 26.0).radius(8.0).fill(oklch(0.3, 0.006, 265.0)).border(1.0, p.hair).mark(mk(p.sc, mat::PILL, 0)));
                    v.push(label(rx - w + 8.0, ry + 18.0, value, 12.0, 500.0, p.txt));
                }
                3 => {
                    for (k, h) in [255.0, 300.0, 350.0, 40.0, 150.0].iter().enumerate() {
                        let cx = rx - 16.0 - k as f32 * 24.0;
                        v.push(bx(cx, ry + 18.0, 16.0, 16.0).radius(8.0).fill(oklch(0.68, 0.15, *h)).mark(mk(p.sc, mat::SWITCH, 0)));
                    }
                }
                _ => {
                    v.push(bx(rx - 110.0, ry + 25.0, 110.0, 4.0).radius(2.0).fill(oklch(0.33, 0.006, 265.0)).mark(mk(p.sc, mat::ON_CARD, 0)));
                    v.push(bx(rx - 110.0, ry + 25.0, 70.0, 4.0).radius(2.0).fill(accent).mark(mk(p.sc, mat::ON_CARD, 0)));
                    v.push(bx(rx - 49.0, ry + 18.0, 18.0, 18.0).radius(9.0).fill(oklch(0.96, 0.0, 0.0)).mark(mk(p.sc, mat::SWITCH, 0)));
                }
            }
        }
    }
    let by = 266.0;
    v.push(bx(20.0, by, 739.0, 132.0).radius(14.0).fill(p.card).border(1.0, p.hair).mark(mk(p.sc, mat::CARD, 0)));
    v.push(label(40.0, by + 18.0, "Keyboard shortcuts", 15.0, 600.0, p.txt));
    v.push(label(40.0, by + 42.0, "Press a key combination to record a new shortcut.", 13.0, 400.0, p.txt2));
    for (i, k) in ["⌘", "⇧", "K"].iter().enumerate() {
        let x = 40.0 + i as f32 * 52.0;
        v.push(bx(x, by + 72.0, 44.0, 44.0).radius(10.0).fill(oklch(0.3, 0.006, 265.0)).border(1.0, p.hair).mark(mk(p.sc, mat::PILL, 0)));
        v.push(label(x + 15.0, by + 84.0, k, 15.0, 600.0, p.txt));
    }
    v.push(bx(589.0, by + 78.0, 150.0, 36.0).radius(10.0).fill(accent).mark(mk(p.sc, mat::PILL, 0)));
    v.push(label(611.0, by + 87.0, "Record shortcut", 13.0, 600.0, oklch(0.18, 0.03, 255.0)));
    v.push(bx(459.0, by + 78.0, 116.0, 36.0).radius(10.0).fill(oklch(0.3, 0.006, 265.0)).border(1.0, p.hair).mark(mk(p.sc, mat::PILL, 0)));
    v.push(label(498.0, by + 87.0, "Reset", 13.0, 600.0, p.txt));
    let names = ["Microphone", "Speakers", "Camera", "Battery"];
    let subs = ["MacBook Pro", "Studio Display", "FaceTime HD", "92 %"];
    for i in 0..4 {
        let x = 20.0 + i as f32 * 189.5;
        v.push(bx(x, 424.0, 172.0, 116.0).radius(14.0).fill(p.card).border(1.0, p.hair).mark(mk(p.sc, mat::CARD, 0)));
        v.push(label(x + 16.0, 440.0, names[i], 13.0, 600.0, p.txt));
        v.push(label(x + 16.0, 462.0, subs[i], 12.0, 400.0, p.txt2));
        v.push(bx(x + 16.0, 502.0, 140.0, 16.0).radius(8.0).fill(oklch(0.27, 0.006, 265.0)).mark(mk(p.sc, mat::ON_CARD, 0)));
        let f = [0.7, 0.45, 0.0, 0.92][i];
        if f > 0.0 {
            v.push(bx(x + 16.0, 502.0, 140.0 * f, 16.0).radius(8.0).fill(accent).mark(mk(p.sc, mat::PILL, 0)));
        }
    }
    v
}

pub(super) fn gi(s: &Lab, p: &P) -> Vec<El> {
    let mut v = vec![
        label(20.0, 4.0, "Voice memo", 24.0, 600.0, p.txt),
        label(20.0, 40.0, "Recording · Studio Display microphone", 13.0, 400.0, p.txt2),
    ];
    let card = |rc: Rect, radius: f32| r(rc).radius(radius).fill(p.card).border(1.0, p.hair).mark(mk(p.sc, mat::CARD, 0));
    for (i, (t, sub)) in [("Transcript", "Live, 2 speakers"), ("Markers", "3 added"), ("Noise", "Voice isolation on")].iter().enumerate() {
        let y = 80.0 + i as f32 * 110.0;
        v.push(card(Rect::new(20.0, y, 200.0, 96.0), 16.0));
        v.push(label(40.0, y + 18.0, t, 14.0, 600.0, p.txt));
        v.push(label(40.0, y + 42.0, sub, 13.0, 400.0, p.txt2));
    }
    v.push(card(Rect::new(240.0, 80.0, 300.0, 316.0), 20.0));
    v.push(label(262.0, 98.0, "00:42.18", 30.0, 600.0, p.txt));
    v.push(label(262.0, 140.0, if s.recording { "Recording" } else { "Paused" }, 13.0, 500.0, oklch(0.75, 0.12, 25.0)));
    for k in 0..30 {
        let h = 8.0 + 40.0 * (0.5 + 0.5 * ((k as f32 * 0.7).sin() * (k as f32 * 0.23 + 1.0).cos())).abs();
        v.push(bx(262.0 + k as f32 * 8.6, 206.0 - h * 0.5, 4.4, h).radius(2.2).fill(oklch(0.5, 0.01, 265.0)).mark(mk(p.sc, mat::BAR, 0)));
    }
    v.push(circle([REC[0], REC[1], 50.0]).fill(oklch(0.27, 0.008, 265.0)).border(1.0, p.hair).mark(mk(p.sc, mat::DIAL, 0)));
    v.push(circle(REC).fill(oklch(0.66, 0.2, 25.0)).mark(mk(p.sc, mat::EMIT, node::REC)));
    for (i, (t, sub)) in [("Agent finished", "Demos rendered"), ("Build passed", "ci · 1m 12s"), ("Review", "No blockers")].iter().enumerate() {
        let y = 80.0 + i as f32 * 110.0;
        v.push(card(Rect::new(560.0, y, 200.0, 96.0), 16.0));
        v.push(label(598.0, y + 18.0, t, 14.0, 600.0, p.txt));
        v.push(label(598.0, y + 42.0, sub, 13.0, 400.0, p.txt2));
        let c = if i == 0 { oklch(0.78, 0.17, 150.0) } else { oklch(0.45, 0.01, 265.0) };
        v.push(bx(578.0, y + 22.0, 10.0, 10.0).radius(5.0).fill(c).mark(mk(p.sc, mat::EMIT, if i == 0 { node::STATUS } else { 0 })));
    }
    v.push(r(PROGRESS).radius(5.0).fill(oklch(0.24, 0.006, 265.0)).mark(mk(p.sc, mat::FLAT, 0)));
    v.push(r(Rect::new(PROGRESS.x, PROGRESS.y, PROGRESS.w * 0.62, PROGRESS.h)).radius(5.0).fill(oklch(0.78, 0.13, 210.0)).mark(mk(p.sc, mat::EMIT, node::PROGRESS)));
    v.push(label(20.0, 452.0, "Uploading to OpenCode · 3 of 5 files", 12.0, 500.0, p.txt2));
    for i in 0..5 {
        let x = 20.0 + i as f32 * 151.0;
        v.push(card(Rect::new(x, 492.0, 136.0, 90.0), 16.0));
        v.push(label(x + 18.0, 510.0, ["Pause", "Marker", "Trim", "Share", "Export"][i], 13.0, 600.0, p.txt));
    }
    v
}

pub(super) fn keys(p: &P) -> Vec<El> {
    let key = oklch(0.29, 0.004, 265.0);
    let mut v = vec![
        r(Rect::new(0.0, 0.0, CW, CH)).radius(32.0).fill(oklch(0.255, 0.004, 265.0)).border(1.0, oklcha(1.0, 0.0, 0.0, 0.05)).mark(mk(p.sc, mat::BODY, 0)),
        label(40.0, 30.0, "OP-1 Field · Control surface", 15.0, 600.0, p.txt),
        label(40.0, 54.0, "Bevels from the SDF catch the light", 12.0, 400.0, p.txt2),
    ];
    let hues = [255.0, 150.0, 60.0, 25.0];
    for (i, h) in hues.iter().enumerate() {
        let cx = 90.0 + i as f32 * 116.0;
        v.push(circle([cx, 170.0, 42.0]).fill(key).mark(mk(p.sc, mat::KNOB, 0)));
        v.push(circle([cx, 140.0, 5.0]).fill(oklch(0.7, 0.14, *h)).mark(mk(p.sc, mat::FLAT, 0)));
    }
    v.push(bx(530.0, 100.0, 210.0, 140.0).radius(18.0).fill(oklch(0.14, 0.01, 265.0)).mark(mk(p.sc, mat::SCREEN, 0)));
    v.push(label(554.0, 124.0, "128 BPM", 26.0, 600.0, oklch(0.85, 0.12, 150.0)));
    v.push(label(554.0, 166.0, "Pattern A · bar 12", 13.0, 400.0, oklch(0.6, 0.06, 150.0)));
    let names = ["C", "D", "E", "F", "G", "A", "B", "C", "D", "E"];
    for i in 0..KEY_COUNT {
        let rc = key_rect(i);
        let accent = accent_key(i);
        v.push(r(rc).radius(14.0).fill(if accent { oklch(0.62, 0.17, 35.0) } else { key }).mark(mk(p.sc, mat::KEY, node::KEY0 + i as u8)));
        v.push(label(rc.x + 12.0, rc.y + 12.0, names[i % KEY_COLS], 12.0, 600.0, if accent { oklch(0.2, 0.03, 35.0) } else { p.txt2 }));
    }
    v
}

pub(super) fn godrays(p: &P) -> Vec<El> {
    let names = [
        "Inbox", "Calendar", "Notes", "Music", "Photos", "Maps", "Files", "Terminal", "Mail", "Weather", "Clock", "Books", "Home", "Wallet",
        "Health", "Code", "Notes", "Rune",
    ];
    let mut v = Vec::with_capacity(2 + 3 * names.len());
    v.push(label(28.0, 70.0, "Good evening", 30.0, 600.0, p.txt));
    v.push(label(28.0, 114.0, "18 apps · light from behind the grid", 14.0, 400.0, p.txt2));
    for (i, &name) in names.iter().enumerate() {
        let (rw, c) = (i / 6, i % 6);
        let (x, y) = (28.0 + c as f32 * 124.0, 190.0 + rw as f32 * 124.0);
        v.push(bx(x, y, 104.0, 104.0).radius(22.0).fill(oklch(0.21, 0.008, 265.0)).border(1.0, p.hair).mark(mk(p.sc, mat::TILE, 0)));
        v.push(bx(x + 16.0, y + 16.0, 36.0, 36.0).radius(11.0).fill(oklch(0.62, 0.12, (i as f32 * 47.0) % 360.0)).mark(mk(p.sc, mat::FLAT, 0)));
        v.push(label(x + 16.0, y + 70.0, name, 13.0, 600.0, p.txt));
    }
    v
}

pub const GODRAY_REST: [f32; 2] = [374.0, 304.0];

pub(super) fn glow(s: &Lab, p: &P) -> Vec<El> {
    let btn = GLOW_BTN;
    let mut v = vec![
        r(btn).radius(btn.h * 0.5).fill(hx(0x7a5cf6)).border(0.5, oklcha(1.0, 0.0, 0.0, 0.16)).shadow(4.0, 10.0, oklcha(0.0, 0.0, 0.0, 0.4)).mark(mk(p.sc, 0, node::GLOW_BUTTON)),
        label(btn.x + 52.0, btn.y + 16.0, "Generate", 15.0, 600.0, Color::WHITE),
        caption(p, btn.x, btn.y + 80.0, "Soft · breathing"),
        fx_card(p, NEON, 16.0, node::NEON),
        label(NEON.x + 18.0, NEON.y + 20.0, "Neon", 15.0, 600.0, hx(0xe6f9ff)),
    ];
    v.extend(lines(p, NEON.x + 18.0, NEON.y + 50.0, 120.0, 3));
    v.push(caption(p, NEON.x, NEON.y + NEON.h + 24.0, if s.neon_on { "Neon · click to switch off" } else { "Neon · click to switch on" }));
    v.push(circle(HOT_DOT).fill(hx(0xfff3dc)).mark(mk(p.sc, 0, node::HOT_DOT)));
    v.push(label(HOT_DOT[0] + 18.0, HOT_DOT[1] - 9.0, "Recording", 13.0, 500.0, oklch(0.88, 0.005, 265.0)));
    v.push(caption(p, HOT_DOT[0] - 10.0, NEON.y + NEON.h + 24.0, "Hot core"));
    v.push(r(AURA).radius(AURA.h * 0.5).fill(oklch(0.2, 0.008, 265.0)).border(0.5, oklcha(1.0, 0.0, 0.0, 0.08)).shadow(6.0, 14.0, oklcha(0.0, 0.0, 0.0, 0.5)).mark(mk(p.sc, 0, node::AURA)));
    v.push(label(AURA.x + 26.0, AURA.y + 18.0, "Ask anything…", 15.0, 400.0, oklch(0.62, 0.01, 265.0)));
    v.push(caption(p, AURA.x, AURA.y + AURA.h + 24.0, "Aura · flowing spectrum"));
    v.push(text("Rune").absolute(GLOW_TEXT.x, GLOW_TEXT.y).font(TextStyle::new(76.0, 600.0)).color(hx(0xfff4e6)).mark(mk(p.sc, 0, node::GLOW_TEXT)));
    v.push(caption(p, GLOW_TEXT.x, AURA.y + AURA.h + 24.0, "Mask · text bloom"));
    v
}

pub(super) fn pulses(p: &P) -> Vec<El> {
    let mut v = vec![
        circle(RADAR).fill(hx(0xf04e5e)).border(0.5, oklcha(1.0, 0.0, 0.0, 0.2)).mark(mk(p.sc, 0, node::RADAR)),
        bx(RADAR[0] - 6.0, RADAR[1] - 6.0, 12.0, 12.0).radius(3.0).fill(oklcha(1.0, 0.0, 0.0, 0.95)).mark(mk(p.sc, 0, 0)),
        caption(p, RADAR[0] - 18.0, RADAR[1] + 70.0, "Radar"),
        circle(AVATAR).fill(oklch(0.33, 0.012, 265.0)).border(1.0, hx(0x34d399)).mark(mk(p.sc, 0, node::AVATAR)),
        label(AVATAR[0] - 10.0, AVATAR[1] - 9.0, "KL", 14.0, 600.0, oklch(0.95, 0.003, 265.0)),
        caption(p, AVATAR[0] - 40.0, AVATAR[1] + 70.0, "Breathing halo"),
        r(LIVE).radius(LIVE.h * 0.5).fill(hx(0xe8315a)).border(0.5, oklcha(1.0, 0.0, 0.0, 0.2)).mark(mk(p.sc, 0, node::LIVE)),
        label(LIVE.x + 28.0, LIVE.y + 8.0, "LIVE", 12.0, 600.0, Color::WHITE),
        caption(p, LIVE.x + 10.0, AVATAR[1] + 70.0, "Heartbeat"),
        fx_card(p, INBOX, 16.0, node::INBOX),
        label(INBOX.x + 18.0, INBOX.y + 20.0, "Inbox", 15.0, 600.0, p.txt),
    ];
    v.extend(lines(p, INBOX.x + 18.0, INBOX.y + 50.0, 120.0, 3));
    v.push(circle(SEND).key("send").fill(hx(0x3d7ff5)).border(0.5, oklcha(1.0, 0.0, 0.0, 0.16)).shadow(4.0, 10.0, oklcha(0.0, 0.0, 0.0, 0.4)).mark(mk(p.sc, 0, node::SEND)));
    v.push(label(SEND[0] - 6.0, SEND[1] - 10.0, "→", 16.0, 600.0, Color::WHITE));
    v.push(caption(p, SEND[0] - 30.0, SEND[1] + 46.0, "Send · ping → ripple"));
    v.push(caption(p, 250.0, 560.0, "Click anywhere for a ripple"));
    v
}

pub(super) fn electric(p: &P) -> Vec<El> {
    let mut v = Vec::new();
    for t in [ARC_A, ARC_B] {
        v.push(circle([t[0], t[1], 9.0]).fill(oklch(0.72, 0.01, 265.0)).border(0.5, oklcha(1.0, 0.0, 0.0, 0.3)).mark(mk(p.sc, 0, node::TERMINALS)));
    }
    v.push(caption(p, ARC_A[0], ARC_A[1] + 40.0, "Arc · click to zap"));
    v.push(fx_card(p, OVERLOAD, 18.0, node::OVERLOAD));
    v.push(label(OVERLOAD.x + 22.0, OVERLOAD.y + 22.0, "Overload", 16.0, 600.0, p.txt));
    v.extend(lines(p, OVERLOAD.x + 22.0, OVERLOAD.y + 56.0, 200.0, 4));
    v.push(caption(p, OVERLOAD.x, OVERLOAD.y + OVERLOAD.h + 26.0, "Border current"));
    v.push(r(CHARGED).key("charged").radius(CHARGED.h * 0.5).fill(hx(0x1b2740)).border(0.5, oklcha(1.0, 0.0, 0.0, 0.14)).shadow(4.0, 10.0, oklcha(0.0, 0.0, 0.0, 0.4)).mark(mk(p.sc, 0, node::CHARGED)));
    v.push(label(CHARGED.x + 86.0, CHARGED.y + 19.0, "Charged", 16.0, 600.0, hx(0xdbe8ff)));
    v.push(caption(p, CHARGED.x, CHARGED.y + CHARGED.h + 26.0, "Hover to charge"));
    v
}

pub(super) fn fire(p: &P) -> Vec<El> {
    let mut v = vec![
        fx_card(p, FLAMES, 18.0, node::FLAMES),
        label(FLAMES.x + 22.0, FLAMES.y + 24.0, "Hot take", 16.0, 600.0, hx(0xfff1e6)),
    ];
    v.extend(lines(p, FLAMES.x + 22.0, FLAMES.y + 58.0, 190.0, 4));
    v.push(caption(p, FLAMES.x, FLAMES.y + FLAMES.h + 26.0, "Flames + embers"));
    v.push(r(PLASMA).radius(PLASMA.h * 0.5).fill(hx(0x15122a)).border(0.5, hx(0xb9a8ff).alpha(0.25)).mark(mk(p.sc, 0, node::PLASMA)));
    v.push(label(PLASMA.x + 106.0, PLASMA.y + 22.0, "Plasma", 16.0, 600.0, hx(0xe9e4ff)));
    v.push(caption(p, PLASMA.x, PLASMA.y + PLASMA.h + 28.0, "Plasma border"));
    v.push(r(DEPLOY).radius(DEPLOY.h * 0.5).fill(hx(0xf2702a)).border(0.5, oklcha(1.0, 0.0, 0.0, 0.16)).shadow(4.0, 10.0, oklcha(0.0, 0.0, 0.0, 0.4)).mark(mk(p.sc, 0, node::DEPLOY)));
    v.push(label(DEPLOY.x + 62.0, DEPLOY.y + 16.0, "Deploy", 15.0, 600.0, Color::WHITE));
    v.push(caption(p, DEPLOY.x, DEPLOY.y + DEPLOY.h + 28.0, "Heat + haze"));
    v
}

pub(super) fn motion(s: &Lab, p: &P) -> Vec<El> {
    let mut v = Vec::with_capacity(11 * 14 + 2);
    // A faint dot grid so travel reads.
    for gy in 0..11 {
        for gx in 0..14 {
            v.push(bx(30.0 + gx as f32 * 55.0, 26.0 + gy as f32 * 55.0, 2.0, 2.0).radius(1.0).fill(oklcha(1.0, 0.0, 0.0, 0.07)).mark(mk(p.sc, 0, 0)));
        }
    }
    // The card sits at its target; the compositor draws it along its track (with blur in flight).
    let c = s.card.target();
    let m = mk(p.sc, 0, node::CARD);
    let (w, h) = (CARD_SIZE[0], CARD_SIZE[1]);
    v.push(
        bx(c.x, c.y, w, h)
            .key("card")
            .radius(14.0)
            .fill(oklch(0.25, 0.008, 265.0))
            .border(0.5, oklcha(1.0, 0.0, 0.0, 0.1))
            .shadow(4.0, 8.0, oklcha(0.0, 0.0, 0.0, 0.35))
            .mark(m)
            .child(bx(12.0, 12.0, 28.0, 28.0).radius(14.0).fill(hx(0x8462fa)))
            .child(label(50.0, 13.0, "Flight 204", 13.0, 600.0, oklch(0.96, 0.003, 265.0)))
            .child(label(50.0, 31.0, "Departing 9:41", 11.0, 400.0, oklch(0.7, 0.01, 265.0)))
            .child(bx(12.0, 66.0, w - 24.0, 6.0).radius(3.0).fill(oklch(0.33, 0.008, 265.0)))
            .child(bx(12.0, 66.0, (w - 24.0) * 0.62, 6.0).radius(3.0).fill(hx(0x22c48a))),
    );
    v.push(caption(p, 300.0, 560.0, "Drag and fling the card"));
    v
}

pub(super) fn lens(p: &P) -> Vec<El> {
    let tiles = [(0x7c4ff0, "Violet"), (0xf07a2c, "Ember"), (0x22b5a4, "Lagoon"), (0xe0559c, "Orchid")];
    let mut v = Vec::new();
    for (i, (c, n)) in tiles.iter().enumerate() {
        let x = 40.0 + i as f32 * 180.0;
        v.push(bx(x, 60.0, 160.0, 80.0).radius(14.0).fill(hx(*c)).border(0.5, oklcha(1.0, 0.0, 0.0, 0.15)).mark(mk(p.sc, 0, node::PAGE)));
        v.push(label(x + 14.0, 110.0, n, 14.0, 600.0, oklcha(1.0, 0.0, 0.0, 0.95)));
    }
    for (i, l) in [
        "Glass bends what is behind it: the rim squeezes the page,",
        "the middle stays sharp, and colour splits only at the edge.",
        "Rune copies the backdrop once per lens and lights the rim.",
    ]
    .iter()
    .enumerate()
    {
        v.push(label(40.0, 176.0 + i as f32 * 24.0, l, 15.0, 400.0, oklch(0.78, 0.01, 265.0)));
    }
    v.push(r(CRT).radius(14.0).fill(hx(0x0c1910)).mark(mk(p.sc, 0, node::CRT)));
    v.push(mono(CRT.x + 18.0, CRT.y + 22.0, "> rune build --release", 13.0, hx(0x4ade80)));
    v.push(mono(CRT.x + 18.0, CRT.y + 44.0, "  compiling rune-fx", 13.0, hx(0x86efac).alpha(0.8)));
    v.push(mono(CRT.x + 18.0, CRT.y + 66.0, "  finished in 1.84 s", 13.0, hx(0x86efac).alpha(0.8)));
    v.push(bx(CRT.x + 18.0, CRT.y + 96.0, 132.0, 14.0).radius(3.0).fill(hx(0x22c55e)).mark(mk(p.sc, 0, node::CRT)));
    v.push(text("Chromatic").absolute(CHROMA.x + 8.0, CHROMA.y + 6.0).font(TextStyle::new(52.0, 600.0)).color(oklch(0.96, 0.003, 265.0)).mark(mk(p.sc, 0, node::CHROMA)));
    v.push(caption(p, 270.0, 560.0, "Drag the glass · click for a shockwave"));
    v
}

pub(super) fn extras(p: &P) -> Vec<El> {
    let mut v = vec![fx_card(p, SKELETON, 16.0, 0)];
    let bar = oklch(0.27, 0.006, 265.0);
    let sk = mk(p.sc, 0, node::SKELETON);
    for i in 0..3 {
        let y = SKELETON.y + 24.0 + i as f32 * 62.0;
        v.push(bx(SKELETON.x + 22.0, y, 36.0, 36.0).radius(18.0).fill(bar).mark(sk));
        v.push(bx(SKELETON.x + 72.0, y + 5.0, 190.0 - i as f32 * 28.0, 11.0).radius(5.5).fill(bar).mark(sk));
        v.push(bx(SKELETON.x + 72.0, y + 23.0, 120.0, 9.0).radius(4.5).fill(bar).mark(sk));
    }
    v.push(caption(p, SKELETON.x, SKELETON.y + SKELETON.h + 24.0, "Skeleton shimmer"));
    v.push(text("Thinking…").absolute(THINKING.x + 6.0, THINKING.y + 8.0).font(TextStyle::new(22.0, 500.0)).color(oklch(0.62, 0.01, 265.0)).mark(mk(p.sc, 0, node::THINKING)));
    v.push(caption(p, THINKING.x + 6.0, THINKING.y + THINKING.h + 16.0, "Text sheen"));
    v.push(fx_card(p, AURORA, 18.0, node::AURORA));
    v.push(label(AURORA.x + 22.0, AURORA.y + AURORA.h - 40.0, "Aurora", 19.0, 600.0, oklch(0.97, 0.003, 265.0)));
    v.push(caption(p, AURORA.x, AURORA.y + AURORA.h + 24.0, "Aurora + static grain"));
    v.push(r(PRO).radius(PRO.h * 0.5).fill(hx(0xe9c46a)).border(0.5, oklcha(1.0, 0.0, 0.0, 0.4)).mark(mk(p.sc, 0, node::PRO)));
    v.push(label(PRO.x + 36.0, PRO.y + 11.0, "PRO", 14.0, 600.0, hx(0x3b2a06)));
    v.push(caption(p, PRO.x, PRO.y + PRO.h + 26.0, "Sparkles · click for a burst"));
    v
}
