#![forbid(unsafe_code)]

use std::borrow::Cow;

use super::*;
use crate::el::{icon, row};
use crate::runtime::PaintCommand;
use crate::{DynamicIconCache, DynamicIconLimits, Icon, OwnedIcon};

static STATIC_DOT: Icon = Icon {
    name: "static-dot",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="5" fill="currentColor"/>"#,
};

#[test]
fn dynamic_owned_icon_renders_survives_eviction_and_updates_generation() {
    struct State {
        current: OwnedIcon,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        row()
            .size(64.0, 32.0)
            .child(icon(&STATIC_DOT, 16.0).key("static"))
            .child(icon(&s.current, 16.0).key("dynamic"))
    }

    let mut cache = DynamicIconCache::new(DynamicIconLimits {
        max_entries: 1,
        max_bytes: 64 * 1024,
        shrink_min_capacity: 2,
    });
    let id1 = cache
        .register_svg(
            "plugin/badge",
            r#"<svg viewBox="0 0 16 16"><rect x="2" y="2" width="12" height="12" fill="currentColor"/></svg>"#,
        )
        .expect("admit gen1");
    let gen1 = cache.get(id1).expect("gen1 handle");

    let mut rt = Runtime::new(
        State { current: gen1 },
        view,
        (64.0, 32.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let glyph_uvs = |rt: &Runtime<State>| -> Vec<[f32; 4]> {
        rt.instances
            .iter()
            .filter(|i| i.kind() == Some(crate::render::Kind::Glyph))
            .map(|i| i.uv)
            .collect()
    };
    let uvs1 = glyph_uvs(&rt);
    assert_eq!(
        uvs1.len(),
        2,
        "static and dynamic icons must both emit glyph quads"
    );

    // Evicting gen1 from the cache must keep the already-mounted view rendering cleanly.
    let id2 = cache
        .register_svg(
            "plugin/badge",
            r#"<svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="6" fill="currentColor"/></svg>"#,
        )
        .expect("admit gen2");
    assert!(
        cache.get(id1).is_none(),
        "evicted id1 must fail generation check"
    );
    rt.frame(0.016);
    assert_eq!(
        glyph_uvs(&rt),
        uvs1,
        "mounted view keeps rendering gen1 after cache eviction"
    );

    // Switching to gen2 (same display name, new monotonic generation) allocates a distinct tile.
    let gen2 = cache.get(id2).expect("gen2 handle");
    rt.update(|s, _| s.current = gen2);
    rt.frame(0.032);
    let uvs2 = glyph_uvs(&rt);
    assert_eq!(uvs2.len(), 2);
    assert_eq!(uvs2[0], uvs1[0], "static icon atlas slot stays unchanged");
    assert_ne!(
        uvs2[1], uvs1[1],
        "new dynamic icon generation must not alias evicted raster"
    );

    // FrameSnapshot borrows static strings with zero allocation and owns dynamic strings.
    let snap = rt.frame_snapshot(0.048);
    let mut borrowed = false;
    let mut owned_seen = false;
    for cmd in &snap.snapshot.commands {
        if let PaintCommand::Icon { name, svg, .. } = cmd {
            match name {
                Cow::Borrowed("static-dot") => {
                    assert!(matches!(svg, Cow::Borrowed(_)));
                    borrowed = true;
                }
                Cow::Owned(n) if n == "plugin/badge" => {
                    assert!(matches!(svg, Cow::Owned(_)));
                    assert!(svg.contains("<circle"));
                    owned_seen = true;
                }
                _ => {}
            }
        }
    }
    assert!(
        borrowed,
        "snapshot should emit Cow::Borrowed for static icon"
    );
    assert!(
        owned_seen,
        "snapshot should emit Cow::Owned for dynamic icon"
    );
}

#[test]
fn dynamic_animated_icon_advances_without_box_leak() {
    let anim = Icon::from_restricted_svg(
        "plugin/pulse",
        r#"<svg viewBox="0 0 16 16"><rect x="3" y="3" width="10" height="10" fill="currentColor"><animate attributeName="opacity" values="0.2;1;0.2" dur="1s" repeatCount="indefinite"/></rect></svg>"#,
    )
    .expect("admit animated icon");

    let mut rt = Runtime::new(
        anim,
        |ic, _| icon(ic, 16.0).key("pulse"),
        (32.0, 32.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Glyph)));
    rt.frame(0.25);
    assert!(rt.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Glyph)));
}
#[test]
fn swapping_dynamic_animated_icons_prunes_stale_playback_clocks() {
    let make_anim = |n: usize| {
        let svg = format!(
            r#"<svg viewBox="0 0 16 16"><rect x="{}" y="2" width="4" height="4" fill="currentColor"><animate attributeName="opacity" values="0.2;1;0.2" dur="1s" repeatCount="2"/></rect></svg>"#,
            n % 10
        );
        Icon::from_restricted_svg(format!("plugin/finite-{n}"), &svg).expect("valid finite anim")
    };

    let mut rt = Runtime::new(
        make_anim(0),
        |ic, _| icon(ic, 16.0).key("slot"),
        (32.0, 32.0),
        Env::new(true, 1.0),
    );
    for i in 0..20 {
        if i > 0 {
            let next = make_anim(i);
            rt.update(|ic, _| *ic = next);
        }
        rt.frame(i as f64 * 0.05);
        assert_eq!(
            rt.core().paint.icon_anim_clock_count(),
            1,
            "stale dynamic icon playback clock leaked on swap {i}"
        );
    }
}
