use super::*;

#[test]
fn tray_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Tray>();
}

#[test]
fn tray_event_menu_opened_is_clone_eq_and_distinct() {
    let opened = TrayEvent::MenuOpened;
    assert_eq!(opened.clone(), TrayEvent::MenuOpened);
    assert_ne!(opened, TrayEvent::Activate { token: None });
    assert_ne!(opened, TrayEvent::Menu("open".into()));
    assert_ne!(opened, TrayEvent::HostChanged(true));
    assert_eq!(format!("{opened:?}"), "MenuOpened");
}

#[test]
fn tray_event_host_changed_is_clone_eq_and_distinct() {
    let shown = TrayEvent::HostChanged(true);
    let hidden = TrayEvent::HostChanged(false);
    assert_eq!(shown.clone(), TrayEvent::HostChanged(true));
    assert_ne!(shown, hidden);
    assert_ne!(shown, TrayEvent::MenuOpened);
    assert_eq!(format!("{shown:?}"), "HostChanged(true)");
    assert_eq!(format!("{hidden:?}"), "HostChanged(false)");
}

#[test]
fn tray_event_theme_changed_is_clone_eq_and_distinct() {
    let dark = TrayEvent::ThemeChanged(true);
    let light = TrayEvent::ThemeChanged(false);
    assert_eq!(dark.clone(), TrayEvent::ThemeChanged(true));
    assert_ne!(dark, light);
    assert_ne!(dark, TrayEvent::HostChanged(true));
    assert_eq!(format!("{dark:?}"), "ThemeChanged(true)");
    assert_eq!(format!("{light:?}"), "ThemeChanged(false)");
}

#[test]
fn taskbar_dark_matches_platform() {
    #[cfg(target_os = "windows")]
    assert!(taskbar_dark().is_some());
    #[cfg(not(target_os = "windows"))]
    assert_eq!(taskbar_dark(), None);
}

#[test]
fn win32_icon_bits_tinted_recolors_alpha_mask_and_zeroes_transparent_rgb() {
    let rgba = [99, 88, 77, 0, 10, 20, 30, 128, 40, 50, 60, 255];
    let (mask_raw, bgra_raw) = win32_icon_bits_tinted(3, 1, &rgba, None).unwrap();
    assert_eq!(mask_raw, [0x80, 0x00]);
    assert_eq!(bgra_raw, [77, 88, 99, 0, 30, 20, 10, 128, 60, 50, 40, 255]);

    let (mask_w, bgra_w) = win32_icon_bits_tinted(3, 1, &rgba, Some(0xff)).unwrap();
    assert_eq!(mask_w, [0x80, 0x00]);
    assert_eq!(bgra_w, [0, 0, 0, 0, 255, 255, 255, 128, 255, 255, 255, 255]);

    let (mask_b, bgra_b) = win32_icon_bits_tinted(3, 1, &rgba, Some(0x00)).unwrap();
    assert_eq!(mask_b, [0x80, 0x00]);
    assert_eq!(bgra_b, [0, 0, 0, 0, 0, 0, 0, 128, 0, 0, 0, 255]);

    assert!(win32_icon_bits_tinted(0, 1, &[], Some(0xff)).is_none());
    assert!(win32_icon_bits_tinted(2, 2, &[0; 12], Some(0x00)).is_none());
}

#[test]
fn tray_icon_template_defaults_false_and_toggles() {
    let plain = TrayIcon::rgba(2, 2, vec![0; 16]);
    assert!(!plain.template);
    let templated = plain.clone().template(true);
    assert!(templated.template);
    assert_ne!(plain, templated);
    assert_eq!(templated.template(false), plain);
}

#[test]
fn tray_icon_multi_scale_builders_preserve_representations_point_size_and_eq() {
    let px_1x = vec![10; 22 * 22 * 4];
    let px_2x = vec![20; 44 * 44 * 4];
    let px_3x = vec![30; 66 * 66 * 4];

    let via_with_rgba = TrayIcon::rgba(22, 22, px_1x.clone())
        .with_rgba(44, 44, px_2x.clone())
        .with_rgba(66, 66, px_3x.clone())
        .point_size(22.0, 22.0)
        .template(true);

    let extra = TrayIcon::rgba(44, 44, px_2x.clone())
        .with_rgba(66, 66, px_3x.clone())
        .point_size(99.0, 99.0)
        .template(false);
    let via_with_rep = TrayIcon::rgba(22, 22, px_1x.clone())
        .point_size(22.0, 22.0)
        .template(true)
        .with_representation(extra);

    assert_eq!(via_with_rgba, via_with_rep);
    assert_eq!(via_with_rgba.bitmap_count(), 3);
    let dims: Vec<(u32, u32, usize)> =
        via_with_rgba.bitmaps().map(|b| (b.width, b.height, b.rgba.len())).collect();
    assert_eq!(dims, vec![(22, 22, 22 * 22 * 4), (44, 44, 44 * 44 * 4), (66, 66, 66 * 66 * 4)]);

    // Signed zero and NaN canonicalize cleanly so Eq holds.
    let neg_zero = TrayIcon::rgba(1, 1, vec![0; 4]).point_size(-0.0, 18.0);
    let pos_zero = TrayIcon::rgba(1, 1, vec![0; 4]).point_size(0.0, 18.0);
    assert_eq!(neg_zero, pos_zero);
    let nan = TrayIcon::rgba(1, 1, vec![0; 4]).point_size(f32::NAN, 18.0);
    assert_eq!(nan, nan.clone());
}

#[test]
fn validate_icon_checks_additional_representations_and_point_size() {
    let valid = TrayIcon::rgba(18, 18, vec![255; 18 * 18 * 4])
        .with_rgba(36, 36, vec![255; 36 * 36 * 4])
        .point_size(18.0, 18.0);
    assert!(validate_icon(&valid).is_ok());

    let short_variant = TrayIcon::rgba(18, 18, vec![255; 18 * 18 * 4]).with_rgba(36, 36, vec![0; 12]);
    assert!(matches!(validate_icon(&short_variant), Err(TrayError::Backend(_))));

    let overflow_variant =
        TrayIcon::rgba(18, 18, vec![255; 18 * 18 * 4]).with_rgba(u32::MAX, 2, Vec::new());
    assert!(matches!(validate_icon(&overflow_variant), Err(TrayError::Backend(_))));

    for (w, h) in [
        (0.0, 18.0),
        (18.0, 0.0),
        (-18.0, 18.0),
        (18.0, -1.0),
        (f32::NAN, 18.0),
        (18.0, f32::INFINITY),
        (f32::NEG_INFINITY, 18.0),
    ] {
        let bad = TrayIcon::rgba(18, 18, vec![255; 18 * 18 * 4]).point_size(w, h);
        assert!(matches!(validate_icon(&bad), Err(TrayError::Backend(_))), "({w}, {h})");
        let spec = TraySpec::new("t", "T", bad);
        assert!(matches!(Tray::new(spec, |_| {}), Err(TrayError::Backend(_))), "({w}, {h})");
    }
}

#[test]
fn macos_resolved_point_size_uses_explicit_point_size_or_bar_thickness() {
    let bar_sized = TrayIcon::rgba(22, 22, vec![0; 22 * 22 * 4]).with_rgba(44, 44, vec![0; 44 * 44 * 4]);
    assert_eq!(macos_resolved_point_size(&bar_sized, 22.0), Some((22.0, 22.0)));

    let wide = TrayIcon::rgba(30, 22, vec![0; 30 * 22 * 4]).with_rgba(60, 44, vec![0; 60 * 44 * 4]);
    assert_eq!(macos_resolved_point_size(&wide, 22.0), Some((30.0, 22.0)));

    let explicit = TrayIcon::rgba(18, 18, vec![0; 18 * 18 * 4])
        .with_rgba(36, 36, vec![0; 36 * 36 * 4])
        .point_size(18.0, 18.0);
    assert_eq!(macos_resolved_point_size(&explicit, 22.0), Some((18.0, 18.0)));

    let invalid = TrayIcon::rgba(18, 18, vec![0; 18 * 18 * 4]).point_size(0.0, 18.0);
    assert_eq!(macos_resolved_point_size(&invalid, 22.0), None);
}

#[test]
fn select_bitmap_for_size_picks_smallest_covering_or_largest_fallback() {
    let icon = TrayIcon::rgba(22, 22, vec![1; 22 * 22 * 4]).with_rgba(44, 44, vec![2; 44 * 44 * 4]);
    assert_eq!(select_bitmap_for_size(&icon, 16, 16).width, 22);
    assert_eq!(select_bitmap_for_size(&icon, 22, 22).width, 22);
    assert_eq!(select_bitmap_for_size(&icon, 24, 24).width, 44);
    assert_eq!(select_bitmap_for_size(&icon, 32, 32).width, 44);
    assert_eq!(select_bitmap_for_size(&icon, 64, 64).width, 44);

    // Independent of insertion order (2x first, 1x second).
    let reversed =
        TrayIcon::rgba(44, 44, vec![2; 44 * 44 * 4]).with_rgba(22, 22, vec![1; 22 * 22 * 4]);
    assert_eq!(select_bitmap_for_size(&reversed, 16, 16).width, 22);
    assert_eq!(select_bitmap_for_size(&reversed, 32, 32).width, 44);

    // Wide aspect ratio chooses 1x at 16px and 2x at 32px.
    let wide = TrayIcon::rgba(32, 16, vec![1; 32 * 16 * 4]).with_rgba(64, 32, vec![2; 64 * 32 * 4]);
    assert_eq!((select_bitmap_for_size(&wide, 16, 16).width, select_bitmap_for_size(&wide, 16, 16).height), (32, 16));
    assert_eq!((select_bitmap_for_size(&wide, 32, 32).width, select_bitmap_for_size(&wide, 32, 32).height), (64, 32));
}

#[test]
fn macos_icon_point_size_preserves_aspect_ratio_and_rejects_invalid() {
    assert_eq!(macos_icon_point_size(32, 32, 22.0), Some((22.0, 22.0)));
    assert_eq!(macos_icon_point_size(44, 44, 22.0), Some((22.0, 22.0)));
    assert_eq!(macos_icon_point_size(64, 32, 22.0), Some((44.0, 22.0)));
    assert_eq!(macos_icon_point_size(16, 32, 22.0), Some((11.0, 22.0)));
    assert_eq!(macos_icon_point_size(48, 24, 24.0), Some((48.0, 24.0)));
    assert_eq!(macos_icon_point_size(0, 32, 22.0), None);
    assert_eq!(macos_icon_point_size(32, 0, 22.0), None);
    assert_eq!(macos_icon_point_size(0, 0, 22.0), None);
    assert_eq!(macos_icon_point_size(32, 32, 0.0), None);
    assert_eq!(macos_icon_point_size(32, 32, -22.0), None);
    assert_eq!(macos_icon_point_size(32, 32, f64::NAN), None);
    assert_eq!(macos_icon_point_size(32, 32, f64::INFINITY), None);
}

#[test]
fn premultiply_rgba_scales_rgb_and_preserves_alpha() {
    let src = [
        255, 128, 64, 255, // opaque
        255, 128, 64, 0,   // transparent -> RGB zeroed
        200, 100, 50, 128, // ~50% alpha
    ];
    let mut dst = [0u8; 12];
    premultiply_rgba(&src, &mut dst);
    assert_eq!(dst, [
        255, 128, 64, 255,
        0, 0, 0, 0,
        100, 50, 25, 128,
    ]);
}

#[test]
fn mac_click_classification_splits_primary_and_secondary_or_control() {
    assert_eq!(classify_mac_click(false, false), MacClickAction::Activate);
    assert_eq!(classify_mac_click(true, false), MacClickAction::ShowMenu);
    assert_eq!(classify_mac_click(false, true), MacClickAction::ShowMenu);
    assert_eq!(classify_mac_click(true, true), MacClickAction::ShowMenu);
}

#[test]
fn enabled_and_checked_handle_action_check_and_separator() {
    assert_eq!(TrayItem::Separator.enabled(false), TrayItem::Separator);
    assert_eq!(TrayItem::Separator.checked(true), TrayItem::Separator);
    assert_eq!(
        TrayItem::action("q", "Quit").enabled(false),
        TrayItem::Action { id: "q".into(), label: "Quit".into(), enabled: false }
    );
    assert_eq!(
        TrayItem::check("hud", "Show HUD", false),
        TrayItem::Check { id: "hud".into(), label: "Show HUD".into(), enabled: true, checked: false }
    );
    assert_eq!(
        TrayItem::check("hud", "Show HUD", false).checked(true).enabled(false),
        TrayItem::Check { id: "hud".into(), label: "Show HUD".into(), enabled: false, checked: true }
    );
    assert_eq!(
        TrayItem::action("mute", "Mute").enabled(false).checked(true),
        TrayItem::Check { id: "mute".into(), label: "Mute".into(), enabled: false, checked: true }
    );
}

#[test]
fn tray_item_submenu_and_key_equivalent_builders_preserve_backward_compat() {
    let sc_q: Shortcut = Shortcut::parse_on("mod+q", crate::KeyPlatform::Windows).unwrap();
    let sc_w: Shortcut = Shortcut::parse_on("mod+w", crate::KeyPlatform::Windows).unwrap();

    // Exhaustive struct-literal construction and destructuring for Action/Check stay intact.
    let raw_action = TrayItem::Action { id: "a".into(), label: "A".into(), enabled: true };
    let TrayItem::Action { id, label, enabled } = raw_action else { unreachable!() };
    assert_eq!((id.as_str(), label.as_str(), enabled), ("a", "A", true));

    let raw_check =
        TrayItem::Check { id: "c".into(), label: "C".into(), enabled: false, checked: true };
    let TrayItem::Check { id, label, enabled, checked } = raw_check else { unreachable!() };
    assert_eq!((id.as_str(), label.as_str(), enabled, checked), ("c", "C", false, true));

    // key_equivalent works on Action and Check and commutes with enabled()/checked().
    let a1 = TrayItem::action("q", "Quit").key_equivalent(sc_q.clone()).enabled(false);
    let a2 = TrayItem::action("q", "Quit").enabled(false).key_equivalent(sc_q.clone());
    assert_eq!(a1, a2);
    assert_eq!(a1.key_equivalent_shortcut(), Some(&sc_q));

    let c1 = TrayItem::action("m", "Mute").key_equivalent(sc_q.clone()).checked(true);
    let c2 = TrayItem::check("m", "Mute", true).key_equivalent(sc_q.clone());
    assert_eq!(c1, c2);
    assert_eq!(c1.key_equivalent_shortcut(), Some(&sc_q));

    // Re-applying key_equivalent replaces rather than double-wrapping.
    let replaced = TrayItem::action("q", "Quit").key_equivalent(sc_q.clone()).key_equivalent(sc_w.clone());
    assert_eq!(replaced, TrayItem::action("q", "Quit").key_equivalent(sc_w.clone()));
    assert_eq!(replaced.key_equivalent_shortcut(), Some(&sc_w));

    // Separator and Submenu ignore key_equivalent; Submenu honors enabled() and ignores checked().
    assert_eq!(TrayItem::Separator.key_equivalent(sc_q.clone()), TrayItem::Separator);
    assert_eq!(TrayItem::Separator.key_equivalent_shortcut(), None);

    let sub = TrayItem::submenu("Recent", [TrayItem::action("doc", "Doc.md")]);
    assert_eq!(sub.clone().key_equivalent(sc_q.clone()), sub);
    assert_eq!(sub.clone().checked(true), sub);
    assert_eq!(sub.key_equivalent_shortcut(), None);
    assert_eq!(
        sub.enabled(false),
        TrayItem::Submenu {
            label: "Recent".into(),
            enabled: false,
            items: vec![TrayItem::action("doc", "Doc.md")],
        }
    );

    // Manually nested internal KeyEquivalent keeps the outermost shortcut cleanly.
    let nested = TrayItem::key_equivalent_raw(
        TrayItem::key_equivalent_raw(TrayItem::action("q", "Quit"), sc_q),
        sc_w.clone(),
    );
    assert_eq!(nested.key_equivalent_shortcut(), Some(&sc_w));
    assert_eq!(dbusmenu_shortcut(&sc_w), vec![vec!["Control", "w"]]);
}

#[test]
fn win32_menu_label_with_shortcut_escapes_base_and_appends_single_tab() {
    let _guard = crate::labels::test_lock();
    crate::set_labels(|_| None);

    assert_eq!(win32_menu_label_with_shortcut("Save & Quit", None), "Save && Quit");
    let sc = Shortcut::parse_on("mod+shift+s", crate::KeyPlatform::Windows).unwrap();
    let formatted = win32_menu_label_with_shortcut("Save & 	Quit\0!", Some(&sc));
    assert_eq!(formatted, format!("Save &&  Quit!\t{}", sc.menu_keycaps().join("+")));
    assert_eq!(formatted.matches('\t').count(), 1);
    if !cfg!(target_os = "macos") {
        assert_eq!(formatted, "Save &&  Quit!\tCtrl+Shift+S");
        let comma = Shortcut::parse_on("mod+comma", crate::KeyPlatform::Windows).unwrap();
        assert_eq!(
            win32_menu_label_with_shortcut("Preferences…", Some(&comma)),
            "Preferences…\tCtrl+,"
        );
    }
}

#[test]
fn validate_icon_checks_pixel_count_and_overflow() {
    assert!(validate_icon(&TrayIcon::rgba(2, 2, vec![0; 16])).is_ok());
    assert!(validate_icon(&TrayIcon::rgba(0, 0, Vec::new())).is_ok());
    assert!(matches!(validate_icon(&TrayIcon::rgba(2, 2, vec![0; 15])), Err(TrayError::Backend(_))));
    assert!(matches!(validate_icon(&TrayIcon::rgba(2, 2, vec![0; 20])), Err(TrayError::Backend(_))));
    assert!(matches!(validate_icon(&TrayIcon::rgba(u32::MAX, 2, Vec::new())), Err(TrayError::Backend(_))));
}

#[test]
fn win32_icon_bits_packs_a_word_aligned_one_bit_mask_and_bgra() {
    // A transparent pixel sets its mask bit; an opaque or partly opaque one leaves it clear.
    let (mask, bgra) = win32_icon_bits(1, 2, &[10, 20, 30, 0, 40, 50, 60, 255]).unwrap();
    assert_eq!(mask, [0x80, 0x00, 0x00, 0x00]);
    assert_eq!(bgra, [30, 20, 10, 0, 60, 50, 40, 255]);
    assert_eq!(win32_icon_bits(1, 1, &[1, 2, 3, 128]).unwrap().0, [0x00, 0x00]);

    for (w, stride) in [(1u32, 2usize), (15, 2), (16, 2), (17, 4), (32, 4), (33, 6)] {
        let h = 3;
        let n = (w * h) as usize;
        let (mask, bgra) = win32_icon_bits(w, h, &[0, 0, 0, 0].repeat(n)).unwrap();
        assert_eq!(mask.len(), stride * h as usize, "width {w}");
        assert_eq!(bgra.len(), n * 4, "width {w}");
        // Every pixel is transparent; padding bits past the last pixel of each row stay clear.
        for row in mask.chunks_exact(stride) {
            for x in 0..stride * 8 {
                let bit = row[x / 8] & (0x80 >> (x % 8)) != 0;
                assert_eq!(bit, x < w as usize, "width {w} bit {x}");
            }
        }
        let (mask, _) = win32_icon_bits(w, h, &[0, 0, 0, 255].repeat(n)).unwrap();
        assert_eq!(mask, vec![0; stride * h as usize], "width {w}");
    }

    // Rows run top-down: the transparent pixel at (16, 1) lands in row 1, byte 2, top bit.
    let mut rgba = [9, 9, 9, 255].repeat(17 * 2);
    rgba[(17 + 16) * 4 + 3] = 0;
    assert_eq!(win32_icon_bits(17, 2, &rgba).unwrap().0, [0, 0, 0, 0, 0, 0, 0x80, 0]);
}

#[test]
fn win32_icon_bits_rejects_empty_and_mismatched_icons() {
    assert!(win32_icon_bits(0, 0, &[]).is_none());
    assert!(win32_icon_bits(0, 4, &[]).is_none());
    assert!(win32_icon_bits(4, 0, &[]).is_none());
    assert!(win32_icon_bits(2, 2, &[0; 15]).is_none());
    assert!(win32_icon_bits(2, 2, &[0; 20]).is_none());
    assert!(win32_icon_bits(u32::MAX, u32::MAX, &[]).is_none());
}

#[test]
fn macos_screen_rect_to_physical_flips_y_scales_and_rejects_invalid() {
    // Retina 2x primary display (height 982 pt); menu bar at top: AppKit y = 982 - 24 = 958.
    assert_eq!(
        macos_screen_rect_to_physical(1200.0, 958.0, 28.0, 24.0, 982.0, 2.0),
        Some([2400, 0, 56, 48])
    );
    // Secondary display to the left of primary (negative x and negative top_y when taller).
    assert_eq!(
        macos_screen_rect_to_physical(-200.0, 1056.0, 28.0, 24.0, 982.0, 1.0),
        Some([-200, -98, 28, 24])
    );
    // Invalid / zero / negative / non-finite dimensions return None.
    assert_eq!(macos_screen_rect_to_physical(0.0, 0.0, 0.0, 24.0, 982.0, 2.0), None);
    assert_eq!(macos_screen_rect_to_physical(0.0, 0.0, 28.0, -1.0, 982.0, 2.0), None);
    assert_eq!(macos_screen_rect_to_physical(0.0, 0.0, 28.0, 24.0, 0.0, 2.0), None);
    assert_eq!(macos_screen_rect_to_physical(0.0, 0.0, 28.0, 24.0, 982.0, 0.0), None);
    assert_eq!(macos_screen_rect_to_physical(f64::NAN, 0.0, 28.0, 24.0, 982.0, 2.0), None);
    assert_eq!(macos_screen_rect_to_physical(0.0, f64::INFINITY, 28.0, 24.0, 982.0, 2.0), None);
}

#[test]
fn a_short_icon_is_refused() {
    let spec = TraySpec::new("t", "T", TrayIcon::rgba(2, 2, vec![0; 3]));
    assert!(matches!(Tray::new(spec, |_| {}), Err(TrayError::Backend(_))));
}

#[test]
fn overflowing_icon_dimensions_are_refused() {
    for (width, height) in [(1u32 << 31, 1u32 << 31), (u32::MAX, u32::MAX), (u32::MAX, 2)] {
        let spec = TraySpec::new("t", "T", TrayIcon::rgba(width, height, Vec::new()));
        assert!(matches!(Tray::new(spec, |_| {}), Err(TrayError::Backend(_))));
    }
}

#[test]
fn tray_menu_labels_escape_platform_mnemonics_and_control_markers() {
    assert_eq!(win32_menu_label("Save & Quit"), "Save && Quit");
    assert_eq!(win32_menu_label("A\tB\0C"), "A BC");
    assert_eq!(win32_menu_label("open_file"), "open_file");
    assert_eq!(win32_menu_label(""), "");

    assert_eq!(dbusmenu_label("open_file"), "open__file");
    assert_eq!(dbusmenu_label("Save & Quit"), "Save & Quit");
    assert_eq!(dbusmenu_label("A\0B"), "AB");
    assert_eq!(dbusmenu_label(""), "");
}

#[test]
fn utf16_truncation_never_splits_a_surrogate_pair() {
    let tip = format!("{}\u{1F600}", "a".repeat(126));
    let units = truncate_utf16(&tip, 127);
    assert_eq!(units.len(), 126);
    assert_eq!(String::from_utf16(&units).unwrap(), "a".repeat(126));

    let fits = format!("{}\u{1F600}", "a".repeat(125));
    let units = truncate_utf16(&fits, 127);
    assert_eq!(units.len(), 127);
    assert_eq!(String::from_utf16(&units).unwrap(), fits);
}

#[test]
fn dbusmenu_ids_stay_stable_and_never_switch_kind_across_updates() {
    let mut menu = DbusMenu::new(vec![
        TrayItem::action("show", "Show"),
        TrayItem::Separator,
        TrayItem::action("quit", "Quit"),
    ]);
    assert_eq!(menu.revision(), 1);
    let initial_ids: Vec<i32> = menu.ids().collect();
    assert_eq!(initial_ids.len(), 3);
    let (show_id, sep_id, quit_id) = (initial_ids[0], initial_ids[1], initial_ids[2]);

    // Inserting an action before the separator must not reuse the separator's id for the new
    // action or the quit action's id for the separator.
    assert!(menu.update(vec![
        TrayItem::action("show", "Show"),
        TrayItem::action("disconnect", "Disconnect"),
        TrayItem::Separator,
        TrayItem::action("quit", "Quit"),
    ]));
    assert_eq!(menu.revision(), 2);
    let updated_ids: Vec<i32> = menu.ids().collect();
    assert_eq!(updated_ids.len(), 4);
    let disconnect_id = updated_ids[1];
    assert_eq!(updated_ids[0], show_id);
    assert_eq!(updated_ids[2], sep_id);
    assert_eq!(updated_ids[3], quit_id);
    assert!(!initial_ids.contains(&disconnect_id));
    assert_eq!(menu.action_id(disconnect_id), Some("disconnect"));
    assert_eq!(menu.action_id(sep_id), None);
    assert_eq!(menu.action_id(quit_id), Some("quit"));

    // Removing the action keeps the remaining items' ids and retires the removed id.
    menu.update(vec![
        TrayItem::action("show", "Show"),
        TrayItem::Separator,
        TrayItem::action("quit", "Quit"),
    ]);
    assert_eq!(menu.ids().collect::<Vec<_>>(), vec![show_id, sep_id, quit_id]);
    assert_eq!(menu.action_id(disconnect_id), None);
    assert!(menu.properties(disconnect_id).is_empty());

    // Replacing a separator with an action at the same slot allocates a fresh id.
    menu.update(vec![
        TrayItem::action("show", "Show"),
        TrayItem::action("about", "About"),
        TrayItem::action("quit", "Quit"),
    ]);
    let replaced_ids: Vec<i32> = menu.ids().collect();
    assert_eq!(replaced_ids[0], show_id);
    assert_ne!(replaced_ids[1], sep_id);
    assert_ne!(replaced_ids[1], disconnect_id);
    assert_eq!(replaced_ids[2], quit_id);
}

#[test]
fn dbusmenu_actions_emit_explicit_type_and_enabled_properties() {
    let mut menu = DbusMenu::new(vec![
        TrayItem::action("show", "Show_Now"),
        TrayItem::Separator,
        TrayItem::action("quit", "Quit").enabled(false),
    ]);
    let ids: Vec<i32> = menu.ids().collect();
    let (show_id, sep_id, quit_id) = (ids[0], ids[1], ids[2]);

    assert_eq!(menu.properties(DBUSMENU_ROOT), vec![
        ("children-display", DbusMenuValue::StaticStr("submenu")),
    ]);
    assert_eq!(menu.properties(show_id), vec![
        ("type", DbusMenuValue::StaticStr("standard")),
        ("label", DbusMenuValue::Str("Show__Now".into())),
        ("enabled", DbusMenuValue::Bool(true)),
    ]);
    assert_eq!(menu.properties(sep_id), vec![
        ("type", DbusMenuValue::StaticStr("separator")),
    ]);
    assert_eq!(menu.properties(quit_id), vec![
        ("type", DbusMenuValue::StaticStr("standard")),
        ("label", DbusMenuValue::Str("Quit".into())),
        ("enabled", DbusMenuValue::Bool(false)),
    ]);
    assert_eq!(menu.action_id(quit_id), None);

    // Re-enabling a previously disabled item must explicitly emit enabled = true.
    menu.update(vec![
        TrayItem::action("show", "Show_Now"),
        TrayItem::Separator,
        TrayItem::action("quit", "Quit").enabled(true),
    ]);
    assert_eq!(menu.properties(quit_id), vec![
        ("type", DbusMenuValue::StaticStr("standard")),
        ("label", DbusMenuValue::Str("Quit".into())),
        ("enabled", DbusMenuValue::Bool(true)),
    ]);
    assert_eq!(menu.action_id(quit_id), Some("quit"));
}

#[test]
fn dbusmenu_duplicate_action_ids_and_multiple_separators_get_distinct_ids() {
    let mut menu = DbusMenu::new(vec![
        TrayItem::action("dup", "First"),
        TrayItem::Separator,
        TrayItem::action("dup", "Second"),
        TrayItem::Separator,
    ]);
    let ids: Vec<i32> = menu.ids().collect();
    assert_eq!(ids.len(), 4);
    assert_ne!(ids[0], ids[2]);
    assert_ne!(ids[1], ids[3]);
    assert!(ids.iter().all(|&id| id > DBUSMENU_ROOT));

    // Re-adding a removed action gives it a fresh id instead of reusing a retired one.
    let removed_sep = ids[3];
    menu.update(vec![
        TrayItem::action("dup", "First"),
        TrayItem::Separator,
        TrayItem::action("dup", "Second"),
    ]);
    assert!(menu.properties(removed_sep).is_empty());
    menu.update(vec![
        TrayItem::action("dup", "First"),
        TrayItem::Separator,
        TrayItem::action("dup", "Second"),
        TrayItem::Separator,
    ]);
    let ids_after: Vec<i32> = menu.ids().collect();
    assert_eq!(&ids_after[..3], &ids[..3]);
    assert_ne!(ids_after[3], removed_sep);
}

#[test]
fn dbusmenu_check_items_emit_toggle_properties_keep_ids_and_never_reuse_action_ids() {
    let mut menu = DbusMenu::new(vec![
        TrayItem::action("hud", "HUD"),
        TrayItem::check("mute", "Mute_Audio", false),
        TrayItem::check("locked", "Locked", true).enabled(false),
    ]);
    let ids: Vec<i32> = menu.ids().collect();
    let (hud_action_id, mute_id, locked_id) = (ids[0], ids[1], ids[2]);

    assert_eq!(menu.properties(mute_id), vec![
        ("type", DbusMenuValue::StaticStr("standard")),
        ("label", DbusMenuValue::Str("Mute__Audio".into())),
        ("enabled", DbusMenuValue::Bool(true)),
        ("toggle-type", DbusMenuValue::StaticStr("checkmark")),
        ("toggle-state", DbusMenuValue::Int(0)),
    ]);
    assert_eq!(menu.properties(locked_id), vec![
        ("type", DbusMenuValue::StaticStr("standard")),
        ("label", DbusMenuValue::Str("Locked".into())),
        ("enabled", DbusMenuValue::Bool(false)),
        ("toggle-type", DbusMenuValue::StaticStr("checkmark")),
        ("toggle-state", DbusMenuValue::Int(1)),
    ]);
    assert_eq!(menu.action_id(mute_id), Some("mute"));
    assert_eq!(menu.action_id(locked_id), None);

    // Flipping checked keeps the Check item's id; replacing Action("hud") with Check("hud")
    // allocates a fresh id so libdbusmenu-qt never reuses an Action id as a Check id.
    menu.update(vec![
        TrayItem::check("hud", "HUD", true),
        TrayItem::check("mute", "Mute_Audio", true),
        TrayItem::check("locked", "Locked", true).enabled(false),
    ]);
    let updated: Vec<i32> = menu.ids().collect();
    assert_ne!(updated[0], hud_action_id);
    assert_eq!(updated[1], mute_id);
    assert_eq!(updated[2], locked_id);
    assert_eq!(menu.action_id(updated[0]), Some("hud"));
    assert_eq!(menu.properties(mute_id), vec![
        ("type", DbusMenuValue::StaticStr("standard")),
        ("label", DbusMenuValue::Str("Mute__Audio".into())),
        ("enabled", DbusMenuValue::Bool(true)),
        ("toggle-type", DbusMenuValue::StaticStr("checkmark")),
        ("toggle-state", DbusMenuValue::Int(1)),
    ]);
}

#[cfg(target_os = "windows")]
#[test]
fn windows_tooltip_truncation_keeps_utf16_surrogate_pairs_intact() {
    // 126 ASCII chars (126 UTF-16 units) + 1 emoji (2 UTF-16 units = 128 > 127 max).
    let tip = format!("{}\u{1F600}", "a".repeat(126));
    let mut d = native::data(std::ptr::null_mut(), 0);
    native::set_tip(&mut d, &tip);
    let len = d.szTip.iter().position(|&c| c == 0).unwrap();
    assert!(String::from_utf16(&d.szTip[..len]).is_ok(), "tooltip split a UTF-16 surrogate pair: {:?}", &d.szTip[len.saturating_sub(2)..len]);
    assert_eq!(len, 126);
}

#[test]
fn scaled_icon_size_preserves_aspect_ratio_and_clamps_to_at_least_one() {
    assert_eq!(scaled_icon_size(64, 64, 32), (32, 32));
    assert_eq!(scaled_icon_size(16, 16, 32), (32, 32));
    assert_eq!(scaled_icon_size(32, 32, 32), (32, 32));
    assert_eq!(scaled_icon_size(64, 32, 32), (32, 16));
    assert_eq!(scaled_icon_size(32, 64, 32), (16, 32));
    assert_eq!(scaled_icon_size(16, 8, 32), (32, 16));
    assert_eq!(scaled_icon_size(100, 1, 32), (32, 1));
    assert_eq!(scaled_icon_size(1, 100, 32), (1, 32));
    assert_eq!(scaled_icon_size(0, 32, 32), (0, 0));
    assert_eq!(scaled_icon_size(32, 0, 32), (0, 0));
    assert_eq!(scaled_icon_size(32, 32, 0), (0, 0));
}

#[cfg(feature = "png")]
fn encode_test_png(
    width: u32,
    height: u32,
    color: rune_codecs::png::ColorType,
    data: &[u8],
) -> Vec<u8> {
    rune_codecs::png::encode_raw(
        width,
        height,
        color,
        rune_codecs::png::BitDepth::Eight,
        data,
        None,
        None,
        &rune_codecs::png::EncodeOptions::default(),
    )
    .expect("valid PNG")
}

#[cfg(feature = "png")]
#[test]
fn tray_icon_from_png_decodes_rgba_rgb_and_transparent_pixels() {
    let rgba = vec![
        255, 0, 0, 255,     // opaque red
        0, 255, 0, 128,     // semi-transparent green (straight alpha)
        0, 0, 255, 0,       // fully transparent blue
        10, 20, 30, 255,    // opaque dark
        200, 150, 100, 64,  // translucent warm
        0, 0, 0, 0,         // transparent black
    ];
    let png = encode_test_png(3, 2, rune_codecs::png::ColorType::Rgba, &rgba);
    let icon = TrayIcon::from_png(&png).expect("decode 3x2 RGBA PNG");
    assert_eq!(icon.width, 3);
    assert_eq!(icon.height, 2);
    assert_eq!(icon.rgba, rgba);
    assert!(!icon.template);
    assert!(validate_icon(&icon).is_ok());

    let templated = icon.clone().template(true);
    assert!(templated.template);

    // 3-channel opaque RGB PNG expands to straight RGBA with alpha = 255.
    let rgb = vec![12, 34, 56, 200, 210, 220];
    let rgb_png = encode_test_png(2, 1, rune_codecs::png::ColorType::Rgb, &rgb);
    let rgb_icon = TrayIcon::from_png(&rgb_png).expect("decode 2x1 RGB PNG");
    assert_eq!(rgb_icon.width, 2);
    assert_eq!(rgb_icon.height, 1);
    assert_eq!(rgb_icon.rgba, vec![12, 34, 56, 255, 200, 210, 220, 255]);
}

#[cfg(feature = "png")]
#[test]
fn tray_icon_from_png_resized_downscales_upscales_keeps_aspect_and_avoids_dark_halos() {
    // 64x64: left half opaque white, right half fully transparent black.
    // Downscaling to 16x16 must keep opaque white on the left, fully transparent on the right,
    // and never darken edge RGB pixels by mixing transparent black RGB.
    let mut src = vec![0u8; 64 * 64 * 4];
    for y in 0..64 {
        for x in 0..32 {
            let i = (y * 64 + x) * 4;
            src[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
        }
    }
    let png = encode_test_png(64, 64, rune_codecs::png::ColorType::Rgba, &src);
    let down = TrayIcon::from_png_resized(&png, 16).expect("downscale 64x64 -> 16x16");
    assert_eq!((down.width, down.height), (16, 16));
    assert_eq!(down.rgba.len(), 16 * 16 * 4);
    assert!(validate_icon(&down).is_ok());
    for y in 0..16 {
        for x in 0..16 {
            let p = &down.rgba[(y * 16 + x) * 4..(y * 16 + x + 1) * 4];
            if x < 8 {
                assert_eq!(p, &[255, 255, 255, 255], "opaque left side at ({x}, {y})");
            } else {
                assert_eq!(p, &[0, 0, 0, 0], "transparent right side at ({x}, {y})");
            }
        }
    }

    // Odd ratio (3x1: white opaque + transparent black + white opaque -> 2x1) exercises premul
    // blending at the transparent boundary: visible pixels must stay bright white (no gray halo).
    let edge_src = vec![
        255, 255, 255, 255,
        0, 0, 0, 0,
        255, 255, 255, 255,
    ];
    let edge_png = encode_test_png(3, 1, rune_codecs::png::ColorType::Rgba, &edge_src);
    let edge_down = TrayIcon::from_png_resized(&edge_png, 2).expect("downscale 3x1 -> 2x1");
    assert_eq!((edge_down.width, edge_down.height), (2, 1));
    for p in edge_down.rgba.as_chunks::<4>().0 {
        assert_eq!(&p[..3], &[255, 255, 255], "transparent neighbor must not darken RGB");
        assert!(p[3] > 0 && p[3] < 255, "partial alpha expected at boundary, got {}", p[3]);
    }

    // Identity size returns exact pixels unchanged.
    let same = TrayIcon::from_png_resized(&png, 64).expect("identity 64x64 -> 64x64");
    assert_eq!((same.width, same.height), (64, 64));
    assert_eq!(same.rgba, src);

    // Upscale small 4x4 PNG to 16x16.
    let small_rgba = [40, 120, 220, 255].repeat(4 * 4);
    let small_png = encode_test_png(4, 4, rune_codecs::png::ColorType::Rgba, &small_rgba);
    let up = TrayIcon::from_png_resized(&small_png, 16).expect("upscale 4x4 -> 16x16");
    assert_eq!((up.width, up.height), (16, 16));
    assert_eq!(up.rgba, [40, 120, 220, 255].repeat(16 * 16));

    // Rectangular PNG preserves aspect ratio (64x32 -> 32x16 and 32x64 -> 16x32).
    let wide_png = encode_test_png(64, 32, rune_codecs::png::ColorType::Rgba, &[10, 20, 30, 255].repeat(64 * 32));
    let wide = TrayIcon::from_png_resized(&wide_png, 32).expect("resize 64x32 -> 32x16");
    assert_eq!((wide.width, wide.height), (32, 16));
    assert!(validate_icon(&wide).is_ok());

    let tall_png = encode_test_png(32, 64, rune_codecs::png::ColorType::Rgba, &[10, 20, 30, 255].repeat(32 * 64));
    let tall = TrayIcon::from_png_resized(&tall_png, 32).expect("resize 32x64 -> 16x32");
    assert_eq!((tall.width, tall.height), (16, 32));
    assert!(validate_icon(&tall).is_ok());

    // Fully transparent PNG stays fully transparent.
    let clear_png = encode_test_png(16, 16, rune_codecs::png::ColorType::Rgba, &vec![0u8; 16 * 16 * 4]);
    let clear = TrayIcon::from_png_resized(&clear_png, 8).expect("resize clear 16x16 -> 8x8");
    assert_eq!((clear.width, clear.height), (8, 8));
    assert_eq!(clear.rgba, vec![0u8; 8 * 8 * 4]);
}

#[cfg(feature = "png")]
#[test]
fn tray_icon_from_png_rejects_invalid_bytes_and_out_of_range_sizes() {
    let valid_png = encode_test_png(4, 4, rune_codecs::png::ColorType::Rgba, &[255; 4 * 4 * 4]);
    let mut corrupted = valid_png.clone();
    let mid = corrupted.len() / 2;
    corrupted[mid] ^= 0xFF;

    for bad in [&[][..], b"not a png", &valid_png[..12], &corrupted] {
        assert!(matches!(TrayIcon::from_png(bad), Err(TrayError::Backend(_))));
        assert!(matches!(TrayIcon::from_png_resized(bad, 32), Err(TrayError::Backend(_))));
    }

    assert!(matches!(TrayIcon::from_png_resized(&valid_png, 0), Err(TrayError::Backend(_))));
    assert!(matches!(
        TrayIcon::from_png_resized(&valid_png, MAX_PNG_SIDE + 1),
        Err(TrayError::Backend(_))
    ));
}

#[cfg(not(feature = "png"))]
#[test]
fn tray_icon_from_png_returns_unsupported_without_png_feature() {
    assert_eq!(TrayIcon::from_png(b"not a png"), Err(TrayError::Unsupported));
    assert_eq!(TrayIcon::from_png_resized(b"not a png", 32), Err(TrayError::Unsupported));
}

#[test]
fn tray_spec_menu_on_primary_click_defaults_false_and_toggles() {
    let icon = TrayIcon::rgba(1, 1, vec![255; 4]);
    let spec = TraySpec::new("dev.rune.app", "App", icon);
    assert!(!spec.menu_on_primary_click);
    let enabled = spec.menu_on_primary_click(true);
    assert!(enabled.menu_on_primary_click);
    let disabled = enabled.menu_on_primary_click(false);
    assert!(!disabled.menu_on_primary_click);
}

#[test]
fn primary_click_opens_menu_truth_table() {
    assert!(!primary_click_opens_menu(false, false));
    assert!(!primary_click_opens_menu(false, true));
    assert!(!primary_click_opens_menu(true, false));
    assert!(primary_click_opens_menu(true, true));
}

#[test]
fn win32_resolved_tip_prefers_tooltip_and_falls_back_to_accessibility_label() {
    assert_eq!(win32_resolved_tip("Tooltip", "Label"), "Tooltip");
    assert_eq!(win32_resolved_tip("Tooltip", ""), "Tooltip");
    assert_eq!(win32_resolved_tip("", "Agent unavailable"), "Agent unavailable");
    assert_eq!(win32_resolved_tip("", ""), "");
}

#[test]
fn dbusmenu_is_empty_tracks_updates() {
    let mut menu = DbusMenu::new(Vec::new());
    assert!(menu.is_empty());
    menu.update(vec![TrayItem::action("quit", "Quit")]);
    assert!(!menu.is_empty());
    menu.update(Vec::new());
    assert!(menu.is_empty());
}
