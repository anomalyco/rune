use super::large_content::{
    LARGE_CONTENT_ICON_PT, LargeContentCacheKey, MAX_ICON_PX, icon_raster_size_px,
    resolve_viewer_item, sanitize_icon_scale, sanitize_point,
};
use super::machine::{self, Effect, Event, LinkState, State};
use crate::text::{Icon, IconSource, OwnedIcon};
use crate::{Cx, El, Env, Runtime, col, el};

static TEST_ICON: Icon = Icon {
    name: "ios-lcv-test",
    view: 24.0,
    body: r#"<rect x="4" y="4" width="16" height="16" fill="currentColor"/>"#,
};

static EMPTY_ICON: Icon = Icon {
    name: "ios-lcv-empty",
    view: 24.0,
    body: "",
};

#[test]
fn icon_scale_and_raster_size_clamp_cleanly() {
    assert_eq!(sanitize_icon_scale(1.0), 1.0);
    assert_eq!(sanitize_icon_scale(2.0), 2.0);
    assert_eq!(sanitize_icon_scale(3.0), 3.0);
    assert_eq!(sanitize_icon_scale(0.0), 1.0);
    assert_eq!(sanitize_icon_scale(-2.0), 1.0);
    assert_eq!(sanitize_icon_scale(f32::NAN), 1.0);
    assert_eq!(sanitize_icon_scale(f32::INFINITY), 1.0);
    assert_eq!(sanitize_icon_scale(5.0), 3.0);

    assert_eq!(icon_raster_size_px(1.0), (LARGE_CONTENT_ICON_PT as u32, 1.0));
    assert_eq!(icon_raster_size_px(2.0), (144, 2.0));
    assert_eq!(icon_raster_size_px(3.0), (216, 3.0));
    let (px, _) = icon_raster_size_px(10.0);
    assert!(px <= MAX_ICON_PX);
}

#[test]
fn sanitize_point_rejects_non_finite_coordinates() {
    assert_eq!(sanitize_point(12.5, 44.0), Some((12.5, 44.0)));
    assert_eq!(sanitize_point(f32::NAN, 10.0), None);
    assert_eq!(sanitize_point(10.0, f32::INFINITY), None);
    assert_eq!(sanitize_point(f32::NEG_INFINITY, 0.0), None);
}

#[test]
fn resolve_viewer_item_gates_on_interaction_enabled_and_cache_key_tracks_changes() {
    fn view(title: &&'static str, _: &mut Cx<&'static str>) -> El {
        col().key("root").size(120.0, 60.0).child(
            el().key("tab")
                .size(60.0, 48.0)
                .large_content(*title, Some(IconSource::from(&TEST_ICON))),
        )
    }

    let mut rt = Runtime::new("Home", view, (120.0, 60.0), Env::new(true, 2.0));
    rt.frame(0.0);

    let hit = rt.large_content_at(20.0, 20.0).expect("hit");
    assert!(
        resolve_viewer_item(false, Some(hit.clone())).is_none(),
        "disabled UILargeContentViewerInteraction must yield None"
    );
    let shown = resolve_viewer_item(true, Some(hit.clone())).expect("enabled hit");
    assert_eq!(shown.title(), Some("Home"));
    assert!(resolve_viewer_item(true, None).is_none());

    let k1 = LargeContentCacheKey::from_item(&hit, 2.0);
    let k2 = LargeContentCacheKey::from_item(&hit, 2.0);
    let k_scale3 = LargeContentCacheKey::from_item(&hit, 3.0);
    assert_eq!(k1, k2);
    assert_ne!(k1, k_scale3);

    rt.update(|t, _| *t = "Library");
    rt.frame(1.0 / 60.0);
    let hit2 = rt.large_content_at(20.0, 20.0).expect("updated hit");
    let k_updated = LargeContentCacheKey::from_item(&hit2, 2.0);
    assert_ne!(k1, k_updated);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn encode_icon_png_renders_static_and_dynamic_icons_and_skips_empty() {
    use super::large_content::encode_icon_png;

    let (bytes, px, scale) =
        encode_icon_png(&IconSource::from(&TEST_ICON), 2.0).expect("static icon png");
    assert_eq!(px, 144);
    assert_eq!(scale, 2.0);
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "valid PNG header");

    let decoder = png::Decoder::new(std::io::Cursor::new(&bytes));
    let mut reader = decoder.read_info().expect("decode png info");
    let mut buf = vec![0u8; reader.output_buffer_size().expect("buffer size")];
    let info = reader.next_frame(&mut buf).expect("decode png frame");
    assert_eq!(info.width, 144);
    assert_eq!(info.height, 144);
    assert_eq!(info.color_type, png::ColorType::Rgba);
    assert!(
        buf[..info.buffer_size()].chunks_exact(4).any(|px| px[3] > 0),
        "rendered icon must contain non-transparent pixels"
    );

    let dyn_icon = OwnedIcon::from_restricted_svg(
        "ios-lcv-dyn",
        r#"<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="8" fill="currentColor"/></svg>"#,
    )
    .expect("valid dynamic icon");
    let (dyn_bytes, dyn_px, dyn_scale) =
        encode_icon_png(&IconSource::from(dyn_icon), 3.0).expect("dynamic icon png");
    assert_eq!(dyn_px, 216);
    assert_eq!(dyn_scale, 3.0);
    assert_eq!(&dyn_bytes[..8], b"\x89PNG\r\n\x1a\n");

    assert!(
        encode_icon_png(&IconSource::from(&EMPTY_ICON), 2.0).is_none(),
        "empty icon produces no UIImage payload"
    );
}

#[test]
fn machine_tracks_large_content_viewer_enabled_and_replays_on_reattach() {
    let mut s = State::default();
    let attached: Vec<_> = machine::step(
        &mut s,
        Event::WindowAttached {
            viewport: (393.0, 852.0),
            scale: 3.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    )
    .into_iter()
    .collect();
    assert!(attached.contains(&Effect::SetLargeContentViewerEnabled(false)));
    assert!(!s.prefs.large_content_viewer_enabled);

    // Idle the display link so a preference flip wakes a redraw.
    drop(machine::step(
        &mut s,
        Event::FrameDone {
            animating: false,
            wake_after_secs: None,
        },
    ));
    assert_eq!(s.link, LinkState::Stopped);

    let on_fx: Vec<_> = machine::step(&mut s, Event::LargeContentViewerEnabledChanged(true))
        .into_iter()
        .collect();
    assert_eq!(
        on_fx,
        vec![
            Effect::SetLargeContentViewerEnabled(true),
            Effect::StartDisplayLink,
        ]
    );
    assert!(s.prefs.large_content_viewer_enabled);

    // Repeating the same state emits no effects.
    let dup_fx: Vec<_> = machine::step(&mut s, Event::LargeContentViewerEnabledChanged(true))
        .into_iter()
        .collect();
    assert!(dup_fx.is_empty());

    // Detaching and reattaching replays the latest enabled state.
    drop(machine::step(&mut s, Event::WindowDetached));
    let reattach_fx: Vec<_> = machine::step(
        &mut s,
        Event::WindowAttached {
            viewport: (393.0, 852.0),
            scale: 3.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    )
    .into_iter()
    .collect();
    assert!(reattach_fx.contains(&Effect::SetLargeContentViewerEnabled(true)));
}