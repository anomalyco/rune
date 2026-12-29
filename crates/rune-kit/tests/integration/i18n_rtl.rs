use rune::render::{Kind, unpack_fade};
use rune::{Cx, Direction, El, Env, PointerPress, Runtime, col, el, text};
use rune_kit::shell::{TabItem, TabItemStatus, TabOrientation};
use rune_kit::{Button, Keybind, Kit, Menu, MenuEntry, MenuItem, TabStrip, context_menu, root};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
}

fn glyphs_in<S>(rt: &Runtime<S>, rect: [f32; 4]) -> Vec<([f32; 4], [f32; 4])> {
    let [rx, ry, rw, rh] = rect;
    let nodes = rt.spatial_nodes();
    let mut out: Vec<([f32; 4], [f32; 4])> = rt
        .instances
        .iter()
        .filter(|inst| inst.kind() == Some(Kind::Glyph))
        .filter_map(|inst| {
            let off = nodes.get(usize::from(inst.spatial_id())).map_or([0.0; 2], |n| n.offset);
            let r = [inst.rect[0] + off[0], inst.rect[1] + off[1], inst.rect[2], inst.rect[3]];
            let cx = r[0] + r[2] * 0.5;
            let cy = r[1] + r[3] * 0.5;
            if !(cx >= rx - 1.0 && cx <= rx + rw + 1.0 && cy >= ry - 1.0 && cy <= ry + rh + 1.0) {
                return None;
            }
            let mut fade = unpack_fade(inst.fade).0;
            let mut sid = usize::from(inst.spatial_id());
            for _ in 0..4 {
                let Some(sn) = (sid != 0).then(|| nodes.get(sid)).flatten() else { break };
                let sw = unpack_fade(sn.fade).0;
                for e in 0..4 {
                    if sw[e].abs() > fade[e].abs() { fade[e] = sw[e]; }
                }
                sid = ((sn.meta >> 8) & 0xFF) as usize;
            }
            Some((r, fade))
        })
        .collect();
    out.sort_by(|a, b| a.0[0].total_cmp(&b.0[0]));
    out
}

#[test]
fn rtl_context_menu_opens_at_physical_pointer_not_mirrored() {
    #[derive(Default)]
    struct S { point: Option<PointerPress> }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let area = el().key("area").w_full().h_full().on_secondary_press(|s: &mut S, p, _| s.point = Some(p));
        let mut layer = Vec::new();
        let body = context_menu("ctx", area, s.point)
            .item(MenuItem::new("Copy"))
            .on_close(|s: &mut S| s.point = None)
            .build(&k, &mut layer);
        root(body, layer).dir(Direction::Rtl)
    }
    let mut rt = Runtime::new(S::default(), view, (600.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);
    // Right-click near the right side at physical x=500.
    rt.secondary_down(500.0, 80.0);
    rt.secondary_up(500.0, 80.0);
    settle(&mut rt);
    let point = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("ctx-point")).expect("point proxy");
    assert!((point.rect[0] - 500.0).abs() < 1.0, "point proxy must stay unmirrored at x=500: {:?}", point.rect);
    let menu = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("ctx-menu")).expect("menu mounted");
    let right = menu.rect[0] + menu.rect[2];
    assert!((right - 500.0).abs() < 1.5, "RTL context menu opens leftward from x=500, got {:?}", menu.rect);
}

#[test]
fn menu_and_submenu_grow_past_min_width_for_long_items_and_clamp_in_narrow_window() {
    struct S;
    fn view(_: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let sub_item = MenuItem::new("A very long submenu option label that exceeds 160 points easily");
        let body = Menu::new("wide")
            .trigger(el().key("trig").size(40.0, 24.0))
            .item(MenuItem::new("Short").shortcut("Ctrl+S"))
            .item(MenuItem::new("A very long top-level menu item label that exceeds 160 points").shortcut("Ctrl+Shift+P"))
            .item(MenuItem::new("More").submenu(vec![MenuEntry::item(sub_item)], true))
            .open(true)
            .build(&k, &mut layer);
        root(col().padding(16.0).child(body), layer)
    }

    let mut rt = Runtime::new(S, view, (1200.0, 400.0), Env::new(true, 1.0));
    settle(&mut rt);
    let menu = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("wide-menu")).unwrap();
    assert!(menu.rect[2] > 260.0, "menu should grow past 160pt min_width to fit long item, got {}", menu.rect[2]);
    let long_label = rt.elements().into_iter().find(|e| e.text.as_deref() == Some("A very long top-level menu item label that exceeds 160 points")).unwrap();
    assert!(!long_label.text_cut, "long menu item label must not truncate when window has room");

    let sub = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("wide-item2-sub-menu")).unwrap();
    assert!(sub.rect[2] > 240.0, "submenu should grow past 160pt min_width to fit long item, got {}", sub.rect[2]);
    let sub_label = rt.elements().into_iter().find(|e| e.text.as_deref() == Some("A very long submenu option label that exceeds 160 points easily")).unwrap();
    assert!(!sub_label.text_cut, "long submenu item label must not truncate when window has room: menu={:?} sub={:?} label={:?} text_size={:?}", menu.rect, sub.rect, sub_label.rect, sub_label.text_size);

    // Inside a narrow 220pt window, the menu still shrinks and clamps inside bounds.
    let mut narrow = Runtime::new(S, view, (220.0, 300.0), Env::new(true, 1.0));
    settle(&mut narrow);
    let narrow_menu = narrow.elements().into_iter().find(|e| e.key.as_deref() == Some("wide-menu")).unwrap();
    assert!(narrow_menu.rect[0] >= 0.0 && narrow_menu.rect[0] + narrow_menu.rect[2] <= 220.5, "narrow menu clamps: {:?}", narrow_menu.rect);
}

#[test]
fn shortcuts_read_left_to_right_in_rtl_menus_buttons_and_keybinds() {
    fn view(rtl: &bool, _: &mut Cx<bool>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let menu = Menu::new("sc")
            .trigger(el().key("trig").size(40.0, 24.0))
            .item(MenuItem::new("Zoom In").key("eq").shortcut("Ctrl+="))
            .item(MenuItem::new("Back").key("arrow").shortcut("Alt+←"))
            .open(true)
            .build(&k, &mut layer);
        let btn = Button::new("Zoom").shortcut("Ctrl+=").show_shortcut().build(&k).key("btn");
        let kb = Keybind::new(&["Ctrl", "Shift", "S"]).build(&k).key("kb");
        let body = col().padding(16.0).gap(8.0).child(menu).child(btn).child(kb);
        let r = root(body, layer);
        if *rtl { r.dir(Direction::Rtl) } else { r }
    }

    let mut ltr = Runtime::new(false, view, (500.0, 300.0), Env::new(true, 1.0));
    let mut rtl = Runtime::new(true, view, (500.0, 300.0), Env::new(true, 1.0));
    settle(&mut ltr);
    settle(&mut rtl);

    // Compare relative glyph positions & sizes inside both menu shortcuts and button shortcut.
    for (item_key, label) in [("eq", "Ctrl+="), ("arrow", "Alt+←")] {
        let ltr_el = ltr.elements().into_iter().find(|e| e.key.as_deref() == Some("shortcut") && e.path.contains(item_key)).unwrap();
        let rtl_el = rtl.elements().into_iter().find(|e| e.key.as_deref() == Some("shortcut") && e.path.contains(item_key)).unwrap();
        let lg = glyphs_in(&ltr, ltr_el.rect);
        let rg = glyphs_in(&rtl, rtl_el.rect);
        assert!(!lg.is_empty(), "{label} should emit glyphs");
        assert_eq!(lg.len(), rg.len(), "{label} glyph count differs in RTL");
        let l0 = lg[0].0[0];
        let r0 = rg[0].0[0];
        for (i, ((lr, _), (rr, _))) in lg.iter().zip(rg.iter()).enumerate() {
            assert!(((lr[0] - l0) - (rr[0] - r0)).abs() <= 1.1 && (lr[2] - rr[2]).abs() <= 1.1 && (lr[3] - rr[3]).abs() <= 1.1,
                "{label} glyph {i} reversed in RTL: LTR={lr:?} RTL={rr:?}\n  all LTR={lg:?}\n  all RTL={rg:?}");
        }
    }

    // Button inline shortcut also stays LTR.
    let ltr_btn_sc = ltr.elements().into_iter().find(|e| e.key.as_deref() == Some("shortcut") && e.path.contains("/btn/")).unwrap();
    let rtl_btn_sc = rtl.elements().into_iter().find(|e| e.key.as_deref() == Some("shortcut") && e.path.contains("/btn/")).unwrap();
    let lg = glyphs_in(&ltr, ltr_btn_sc.rect);
    let rg = glyphs_in(&rtl, rtl_btn_sc.rect);
    assert_eq!(lg.len(), rg.len());
    let (l0, r0) = (lg[0].0[0], rg[0].0[0]);
    for ((lr, _), (rr, _)) in lg.iter().zip(rg.iter()) {
        assert!(((lr[0] - l0) - (rr[0] - r0)).abs() <= 1.1 && (lr[3] - rr[3]).abs() <= 1.1);
    }

    // Keybind keeps keycap order left-to-right in RTL (key0 < key1 < key2).
    let k0 = rtl.elements().into_iter().find(|e| e.path.ends_with("/kb/key0")).unwrap();
    let k1 = rtl.elements().into_iter().find(|e| e.path.ends_with("/kb/key1")).unwrap();
    let k2 = rtl.elements().into_iter().find(|e| e.path.ends_with("/kb/key2")).unwrap();
    assert!(k0.rect[0] < k1.rect[0] && k1.rect[0] < k2.rect[0], "Keybind keycaps must stay LTR in RTL: {:?}, {:?}, {:?}", k0.rect, k1.rect, k2.rect);
}

fn glyph_clips_in<S>(rt: &Runtime<S>, rect: [f32; 4]) -> Vec<([f32; 4], [f32; 4], [f32; 4])> {
    let [rx, ry, rw, rh] = rect;
    let mut out: Vec<([f32; 4], [f32; 4], [f32; 4])> = rt
        .instances
        .iter()
        .filter(|inst| inst.params[1] == Kind::Glyph.as_f32())
        .filter(|inst| {
            let cx = inst.rect[0] + inst.rect[2] * 0.5;
            let cy = inst.rect[1] + inst.rect[3] * 0.5;
            cx >= rx - 1.0 && cx <= rx + rw + 1.0 && cy >= ry - 1.0 && cy <= ry + rh + 1.0
        })
        .map(|inst| (inst.rect, inst.clip, unpack_fade(inst.fade).0))
        .collect();
    out.sort_by(|a, b| a.0[0].total_cmp(&b.0[0]));
    out
}

#[test]
fn tab_strip_fades_titles_at_strip_trailing_edge_and_never_clips_vertically() {
    struct S { active: String, rtl: bool, status: Option<TabItemStatus> }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let badge = || {
            el().size(16.0, 16.0)
                .radius(3.0)
                .fill(k.c.bg_accent)
                .center()
                .child(text("L").font(k.ty.small_medium).color(k.c.text_base))
        };
        let items = vec![
            TabItem::new("latin", "README-long-latin-title-that-reaches-the-fade.md").avatar(badge()).status(s.status),
            TabItem::new("arabic", "مرحبا بالعالم في شريط التبويبات الطويل جدا").avatar(badge()).status(s.status),
            TabItem::new("myanmar", "ကျွန်တော်မြန်မာဘာသာစကား ព្រះរាជាណាចក្រកម្ពុជា (Myanmar)").avatar(badge()).status(s.status),
        ];
        let strip = TabStrip::new("tabs", TabOrientation::Horizontal)
            .tabs(items)
            .viewport_width(Some(420.0))
            .active(Some(s.active.as_str()))
            .on_close(|_: &mut S, _, _| {})
            .build(&k);
        let root = col().w(420.0).h(40.0).child(strip);
        if s.rtl { root.dir(Direction::Rtl) } else { root }
    }

    for rtl in [false, true] {
        // Active Latin and Arabic tabs fade on the strip's trailing edge (physical right in LTR,
        // physical left in RTL) so titles never fade into the leading [L] badge. An empty close
        // slot at rest uses overflow-only `truncate_fade_width` (positive fade width), while an
        // occupied status slot (`slot_at_rest`) uses X-only `clip_fade_x_linear` (negative width).
        for active in ["latin", "arabic"] {
            for (status, linear) in [(None, false), (Some(TabItemStatus::Unread), true)] {
                let mut rt = Runtime::new(S { active: active.into(), rtl, status }, view, (420.0, 40.0), Env::new(true, 1.0));
                settle(&mut rt);
                let tag = format!("t-{active}");
                let avatar = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("avatar") && e.path.contains(&tag)).unwrap();
                let title = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("title") && e.path.contains(&tag)).unwrap();
                let avatar_gs = glyph_clips_in(&rt, avatar.rect);
                assert!(!avatar_gs.is_empty(), "{active} leading [L] badge should emit glyphs (rtl={rtl}, status={status:?})");
                assert_eq!(avatar_gs[0].2, [0.0; 4], "{active} leading [L] badge must not fade (rtl={rtl}, status={status:?})");
                let gs = glyph_clips_in(&rt, title.rect);
                assert!(!gs.is_empty(), "{active} title should emit glyphs (rtl={rtl}, status={status:?})");
                let (_, clip, fade) = gs[0];
                if rtl {
                    assert!(
                        avatar.rect[0] >= title.rect[0] + title.rect[2] - 1.0,
                        "RTL leading [L] badge sits on physical right of {active} title: avatar={:?} title={:?}",
                        avatar.rect,
                        title.rect
                    );
                    if linear {
                        assert!(fade[0] < -1.0, "RTL active {active} title with status slot must fade linearly on left trailing edge: {fade:?}");
                    } else {
                        assert!(fade[0] > 1.0, "RTL active {active} title with empty slot at rest must fade on left trailing edge: {fade:?}");
                    }
                    assert_eq!(fade[2], 0.0, "RTL active {active} title must NOT fade on right leading edge: {fade:?}");
                } else {
                    assert!(
                        avatar.rect[0] + avatar.rect[2] <= title.rect[0] + 1.0,
                        "LTR leading [L] badge sits on physical left of {active} title: avatar={:?} title={:?}",
                        avatar.rect,
                        title.rect
                    );
                    assert_eq!(fade[0], 0.0, "LTR active {active} title must NOT fade on left leading edge: {fade:?}");
                    if linear {
                        assert!(fade[2] < -1.0, "LTR active {active} title with status slot must fade linearly on right trailing edge: {fade:?}");
                    } else {
                        assert!(fade[2] > 1.0, "LTR active {active} title with empty slot at rest must fade on right trailing edge: {fade:?}");
                    }
                }
                // Both `truncate_fade_width` and X-only `clip_fade_x_linear` keep vertical clip
                // strictly wider than the 16 pt title row.
                assert!(
                    clip[1] < title.rect[1] - 2.0 && clip[3] > title.rect[1] + title.rect[3] + 2.0,
                    "active {active} title must not clip vertically to its line box (rtl={rtl}, status={status:?}): clip={clip:?} title={:?}",
                    title.rect
                );
            }
        }

        // Active tall-script (Myanmar/Khmer) tab keeps vertical clip unclipped past the title row
        // in both empty-slot rest fade and occupied-slot linear fade modes.
        for status in [None, Some(TabItemStatus::Unread)] {
            let mut rt = Runtime::new(S { active: "myanmar".into(), rtl, status }, view, (420.0, 40.0), Env::new(true, 1.0));
            settle(&mut rt);
            let title = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("title") && e.path.contains("t-myanmar")).unwrap();
            let gs = glyph_clips_in(&rt, title.rect);
            assert!(!gs.is_empty(), "Myanmar/Khmer title should emit glyphs (rtl={rtl}, status={status:?})");
            for &(_, clip, _) in &gs {
                assert!(
                    clip[1] < title.rect[1] - 2.0 && clip[3] > title.rect[1] + title.rect[3] + 2.0,
                    "Myanmar/Khmer title glyphs must not clip vertically to title box (rtl={rtl}, status={status:?}): clip={clip:?} title={:?}",
                    title.rect
                );
            }
        }

        // Inactive resting and hovered Latin tab in RTL: both fade on physical LEFT (trailing edge)
        // and hovered overlay keeps vertical clip unclipped (`ClipAxes::X`).
        if rtl {
            let mut rt = Runtime::new(S { active: "arabic".into(), rtl: true, status: None }, view, (420.0, 120.0), Env::new(true, 1.0));
            settle(&mut rt);
            let rest = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("rest") && e.path.contains("t-latin")).unwrap();
            let rest_gs = glyph_clips_in(&rt, rest.rect);
            assert!(!rest_gs.is_empty(), "Resting overflowing Latin title should emit glyphs");
            let rest_fade = rest_gs[0].2;
            assert!(rest_fade[0] > 1.0, "RTL resting overflowing Latin title must fade on left trailing edge: {rest_fade:?}");
            assert_eq!(rest_fade[2], 0.0, "RTL resting overflowing Latin title must NOT fade on right leading edge: {rest_fade:?}");

            let (tx, ty) = rt.find("t-latin").unwrap();
            rt.pointer_move(tx, ty);
            settle(&mut rt);
            let hovered = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("hovered") && e.path.contains("t-latin")).unwrap();
            let gs = glyph_clips_in(&rt, hovered.rect);
            assert!(!gs.is_empty(), "Hovered Latin title should emit glyphs");
            let (_, clip, fade) = *gs.last().unwrap();
            assert!(fade[0] < -1.0, "Hovered Latin title in RTL must fade linearly on left trailing edge: {fade:?}");
            assert_eq!(fade[2], 0.0, "Hovered Latin title in RTL must NOT fade on right leading edge: {fade:?}");
            assert!(
                clip[1] < hovered.rect[1] - 2.0 && clip[3] > hovered.rect[1] + hovered.rect[3] + 2.0,
                "Hovered tab overlay must not clip vertically to hovered box: clip={clip:?} hovered={:?}",
                hovered.rect
            );
        }
    }
}
