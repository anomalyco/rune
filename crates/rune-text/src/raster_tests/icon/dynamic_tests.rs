#![forbid(unsafe_code)]

use rune_image::SvgDiagnosticKind;

use crate::icon::dynamic::{
    DYNAMIC_ICONS_GAUGE, DynamicIconCache, DynamicIconError, DynamicIconLimits, IconCacheKey,
    IconSource, OwnedIcon,
};
use crate::{Icon, IconKind, OwnedIconCoverage, TextSystem, icon_coverage, icon_coverage_owned, icon_coverage_owned_scaled, icon_coverage_source};

const CHECK_BODY: &str =
    r#"<path d="M3 8l3 3 7-7" stroke="currentColor" stroke-width="2" fill="none"/>"#;

static STATIC_CHECK: Icon = Icon {
    name: "static-check",
    view: 16.0,
    body: CHECK_BODY,
};

fn rect_svg(x: usize) -> String {
    format!(
        r#"<svg viewBox="0 0 16 16"><rect x="{x}" y="1" width="4" height="4" fill="currentColor"/></svg>"#
    )
}

#[test]
fn static_icon_source_matches_static_path_without_refcount_or_size_growth() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<OwnedIcon>(), 8);
        assert_eq!(std::mem::size_of::<IconSource>(), 16);
    }

    let src = IconSource::from(&STATIC_CHECK);
    let cloned = src.clone();
    assert!(src.is_static());
    assert!(!src.is_dynamic());
    assert_eq!(src, cloned);
    assert!(matches!(
        src.name_cow(),
        std::borrow::Cow::Borrowed("static-check")
    ));
    assert!(matches!(
        src.body_cow(),
        std::borrow::Cow::Borrowed(CHECK_BODY)
    ));

    let cov_static = icon_coverage(&STATIC_CHECK, 16);
    let cov_source = icon_coverage_source(&src, 16);
    assert_eq!(cov_static, cov_source);

    let owned = OwnedIcon::from_parts("dyn-check", 16.0, CHECK_BODY);
    assert_eq!(owned.coverage(16), cov_static);

    let mut text = TextSystem::default();
    let q_static = text
        .icon_quad(&STATIC_CHECK, 16, [0.0, 0.0])
        .expect("static quad");
    let q_source = text
        .icon_quad_source(&src, 16, [0.0, 0.0])
        .expect("source quad");
    assert_eq!(
        q_static.uv, q_source.uv,
        "static IconSource must share the exact atlas entry"
    );

    let double_ref: &&'static Icon = &&STATIC_CHECK;
    let from_double = IconSource::from(double_ref);
    assert_eq!(from_double, src);
}

#[test]
fn restricted_svg_admission_accepts_valid_and_rejects_hostile() {
    let ok = Icon::from_restricted_svg(
        "plugin-check",
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M2 8l4 4 8-8" stroke="currentColor" fill="none"/></svg>"#,
    )
    .expect("valid restricted icon");
    assert_eq!(ok.name(), "plugin-check");
    assert_eq!(ok.view(), 16.0);
    assert!(ok.coverage(16).iter().any(|&c| c > 0));

    let hostile = [
        (
            r#"<!DOCTYPE svg [<!ENTITY lol "lol">]><svg viewBox="0 0 16 16"><path d="M0 0"/></svg>"#,
            SvgDiagnosticKind::DisallowedProlog,
        ),
        (
            r#"<?xml-stylesheet type="text/xsl" href="https://evil.example/x.xsl"?><svg viewBox="0 0 16 16"><path d="M0 0"/></svg>"#,
            SvgDiagnosticKind::DisallowedProlog,
        ),
        (
            r#"<svg viewBox="0 0 16 16"><g><svg:script>alert(1)</svg:script></g><path d="M0 0"/></svg>"#,
            SvgDiagnosticKind::DisallowedElement,
        ),
        (
            r#"<svg viewBox="0 0 16 16"><path d="M0 0" xlink:href="https://evil.example/x"/></svg>"#,
            SvgDiagnosticKind::DisallowedAttribute,
        ),
        (
            r#"<svg viewBox="0 0 16 16"><path a">b"/></svg>"#,
            SvgDiagnosticKind::MalformedXml,
        ),
    ];
    for (svg, want) in hostile {
        let err = Icon::from_restricted_svg("bad", svg).expect_err("hostile SVG must fail closed");
        assert_eq!(err.kind, want, "svg={svg}, err={err:?}");
    }
}

#[test]
fn lru_entry_cap_evicts_oldest_and_fences_stale_generations() {
    let mut cache = DynamicIconCache::new(DynamicIconLimits {
        max_entries: 3,
        max_bytes: 1024 * 1024,
        shrink_min_capacity: 4,
    });
    let id_a = cache.register_svg("a", &rect_svg(1)).expect("insert a");
    let id_b = cache.register_svg("b", &rect_svg(2)).expect("insert b");
    let id_c = cache.register_svg("c", &rect_svg(3)).expect("insert c");
    assert_eq!(cache.len(), 3);

    // `peek` does not change LRU order, whereas `get` promotes `a` to MRU.
    assert!(cache.peek(id_b).is_some());
    let mounted_b = cache.peek(id_b).expect("peek b").clone();
    let got_a = cache.get(id_a).expect("get a promotes to MRU");
    assert_eq!(got_a.name(), "a");

    // Inserting `d` evicts `b` (now LRU), leaving `a`, `c`, `d`.
    let id_d = cache.register_svg("d", &rect_svg(4)).expect("insert d");
    assert_eq!(cache.len(), 3);
    assert_eq!(cache.evictions(), 1);
    assert!(!cache.contains(id_b), "evicted generation must fail lookup");
    assert!(cache.get(id_b).is_none());
    assert!(cache.contains(id_a));
    assert!(cache.contains(id_c));
    assert!(cache.contains(id_d));
    // Reused slot carries a strictly higher generation so stale `id_b` never aliases `id_d`.
    assert_eq!(id_d.slot(), id_b.slot());
    assert!(id_d.generation() > id_b.generation());

    // Already-mounted view holding `mounted_b` stays valid after cache eviction.
    assert_eq!(mounted_b.strong_count(), 1);
    assert!(mounted_b.coverage(16).iter().any(|&c| c > 0));
}

#[test]
fn deduplicates_identical_content_and_respects_byte_budget() {
    let mut cache = DynamicIconCache::new(DynamicIconLimits::DEFAULT);
    let id1 = cache.register_svg("same", &rect_svg(2)).expect("first");
    let id2 = cache.register_svg("same", &rect_svg(2)).expect("dedup");
    assert_eq!(id1, id2);
    assert_eq!(cache.len(), 1);

    // Distinct display name allocates a distinct entry and monotonic OwnedIcon id.
    let id3 = cache
        .register_svg("other", &rect_svg(2))
        .expect("other name");
    assert_ne!(id1, id3);
    assert_ne!(cache.peek(id1).unwrap().id(), cache.peek(id3).unwrap().id());

    let sample = OwnedIcon::from_parts("one", 16.0, CHECK_BODY);
    let one_bytes = sample.approx_bytes();
    let mut tight = DynamicIconCache::new(DynamicIconLimits {
        max_entries: 16,
        max_bytes: one_bytes * 2,
        shrink_min_capacity: 0,
    });
    let k1 = tight.register_parts("k1", 16.0, CHECK_BODY).expect("k1");
    let k2 = tight.register_parts("k2", 16.0, CHECK_BODY).expect("k2");
    assert_eq!(tight.len(), 2);

    // Single oversized entry fails without evicting resident icons.
    let huge_body = format!(r#"<path d="M0 0{}"/>"#, " L1 1".repeat(64));
    let err = tight
        .register_parts("huge", 16.0, huge_body)
        .expect_err("exceeds budget");
    assert!(matches!(err, DynamicIconError::ExceedsByteBudget { .. }));
    assert_eq!(tight.len(), 2);
    assert!(tight.contains(k1));
    assert!(tight.contains(k2));

    // A third normal entry evicts `k1` to stay within `max_bytes`.
    let k3 = tight.register_parts("k3", 16.0, CHECK_BODY).expect("k3");
    assert!(tight.bytes() <= one_bytes * 2);
    assert!(!tight.contains(k1));
    assert!(tight.contains(k2));
    assert!(tight.contains(k3));

    let mut zero = DynamicIconCache::new(DynamicIconLimits {
        max_entries: 0,
        max_bytes: 1024,
        shrink_min_capacity: 0,
    });
    assert_eq!(
        zero.register_parts("x", 16.0, CHECK_BODY),
        Err(DynamicIconError::ZeroCapacity)
    );
}

#[test]
fn clear_retain_trim_hysteresis_and_generation_monotonicity() {
    let mut cache = DynamicIconCache::new(DynamicIconLimits {
        max_entries: 256,
        max_bytes: 2 * 1024 * 1024,
        shrink_min_capacity: 8,
    });
    let mut ids = Vec::new();
    for i in 0..128usize {
        let name = if i.is_multiple_of(2) {
            format!("plugin-a/{i}")
        } else {
            format!("plugin-b/{i}")
        };
        ids.push(cache.register_svg(name, &rect_svg(i % 10)).expect("insert"));
    }
    let peak_cap = cache.slot_capacity();
    assert!(peak_cap >= 128);
    if procwatch::gauges_enabled() {
        assert!(cache.gauge_bytes() >= cache.bytes());
        assert!(DYNAMIC_ICONS_GAUGE.get() >= cache.gauge_bytes() as i64);
    }

    // Simulate unloading plugin-b.
    cache.retain(|_, ic| !ic.name().starts_with("plugin-b/"));
    assert_eq!(cache.len(), 64);

    // Clear invalidates all prior IDs even after truncating slots and re-inserting at slot 0.
    let old_zero = ids[0];
    cache.clear();
    assert_eq!(cache.len(), 0);
    assert_eq!(cache.bytes(), 0);
    assert!(
        cache.slot_capacity() < peak_cap,
        "trim hysteresis must shrink peak slot capacity"
    );
    assert!(cache.get(old_zero).is_none());

    let new_zero = cache
        .register_svg("plugin-a/0", &rect_svg(0))
        .expect("reinsert");
    assert_eq!(new_zero.slot(), 0);
    assert!(new_zero.generation() > old_zero.generation());
    assert!(
        cache.get(old_zero).is_none(),
        "stale id must never resurrect after clear+trim"
    );
    assert!(cache.get(new_zero).is_some());

    // Dropping the cache returns its leased gauge bytes cleanly.
    let leased = cache.gauge_bytes();
    drop(cache);
    if procwatch::gauges_enabled() {
        assert!(leased > 0);
    }
}

#[test]
fn text_system_dynamic_icons_skip_disk_mask_cache_and_bound_derived_caches() {
    let mut text = TextSystem::default();
    text.dynamic_icons_mut().set_limits(DynamicIconLimits {
        max_entries: 4,
        max_bytes: 512 * 1024,
        shrink_min_capacity: 4,
    });

    let id = text
        .register_dynamic_icon_svg(
            "dyn-mono",
            r#"<svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="5" fill="currentColor"/></svg>"#,
        )
        .expect("register mono");
    let owned = text.dynamic_icon(id).expect("resolve mono");
    let dyn_key = IconCacheKey::Dynamic(owned.id());
    let src = IconSource::from(&owned);
    assert_eq!(text.icon_kind_source(&src), IconKind::Mono);
    assert!(text.icon_quad_source(&src, 16, [0.0, 0.0]).is_some());
    assert!(
        !text.raster.masks.has_icon_key(dyn_key),
        "dynamic icons must not pollute the cross-launch startup mask cache"
    );

    // Explicit removal purges derived atlas and classification caches.
    assert!(text.remove_dynamic_icon(id).is_some());
    assert!(text.dynamic_icon(id).is_none());
    assert!(!text.atlas.has_icon_key(dyn_key));
    assert!(!text.raster.color_icons.has_dynamic_kind(owned.id()));

    // Independent OwnedIcons with identical markup still receive distinct monotonic cache keys.
    let first = OwnedIcon::from_parts("dup", 16.0, CHECK_BODY);
    let second = OwnedIcon::from_parts("dup", 16.0, CHECK_BODY);
    assert_ne!(first.id(), second.id());
    assert_ne!(
        IconSource::from(&first).cache_key(),
        IconSource::from(&second).cache_key()
    );

    // Dynamic SMIL icons evict unused dynamic plans instead of permanently wedging at MAX_CACHED_PLANS.
    let anim_svg = r#"<svg viewBox="0 0 16 16"><rect x="2" y="2" width="12" height="12"><animate attributeName="opacity" values="0.2;1;0.2" dur="1s" repeatCount="indefinite"/></rect></svg>"#;
    for i in 0..270 {
        let ic = OwnedIcon::from_restricted_svg(format!("spin-{i}"), anim_svg).expect("valid anim");
        let s = IconSource::from(ic);
        assert_eq!(
            text.icon_kind_source(&s),
            IconKind::AnimatedMono,
            "dynamic animated icon {i} must stay animated via LRU dynamic plan eviction"
        );
    }

    // Dynamic kind classifications stay strictly bounded across churn.
    for i in 0..1400usize {
        let ic = OwnedIcon::from_parts(format!("churn-{i}"), 16.0, CHECK_BODY);
        let _ = text.icon_kind_source(&IconSource::from(ic));
        if i.is_multiple_of(300) {
            text.begin_frame();
        }
    }
    text.begin_frame();
    assert!(text.raster.color_icons.dynamic_kind_count() <= 1024);

    #[cfg(feature = "svg")]
    {
        let cid = text
            .register_dynamic_icon_svg(
                "dyn-color",
                r##"<svg viewBox="0 0 16 16"><rect x="2" y="2" width="12" height="12" fill="#336699"/></svg>"##,
            )
            .expect("register color");
        let c_owned = text.dynamic_icon(cid).expect("resolve color");
        let c_src = IconSource::from(&c_owned);
        assert_eq!(text.icon_kind_source(&c_src), IconKind::Color);
        let px = text
            .color_icon_source(&c_src, 16, rune_core::color::Color::WHITE, false)
            .expect("color pixels");
        assert_eq!(px.size(), (16, 16));
        assert!(text.remove_dynamic_icon(cid).is_some());
    }
}
#[test]
fn cross_cache_ids_do_not_collide_and_zero_nan_view_bits_canonicalize() {
    let mut cache_a = DynamicIconCache::default();
    let mut cache_b = DynamicIconCache::default();
    let id_a = cache_a
        .register_parts("icon", 16.0, CHECK_BODY)
        .expect("insert a");
    let id_b = cache_b
        .register_parts("icon", 16.0, CHECK_BODY)
        .expect("insert b");
    assert_eq!(id_a.slot(), 0);
    assert_eq!(id_b.slot(), 0);
    assert_ne!(id_a.generation(), id_b.generation());
    assert!(
        cache_b.get(id_a).is_none(),
        "window A id must never resolve in window B cache"
    );
    assert!(cache_b.remove(id_a).is_none());
    assert!(cache_a.contains(id_a));

    // -0.0 and +0.0 deduplicate identically, as do distinct NaN bit patterns.
    let neg_zero = cache_a
        .register_parts("z", -0.0, CHECK_BODY)
        .expect("insert -0.0");
    let pos_zero = cache_a
        .register_parts("z", 0.0, CHECK_BODY)
        .expect("dedup +0.0");
    assert_eq!(neg_zero, pos_zero);

    let nan1 = f32::from_bits(0x7fc0_0001);
    let nan2 = f32::from_bits(0x7fc0_0002);
    let n1 = cache_a
        .register_parts("nan", nan1, CHECK_BODY)
        .expect("insert nan1");
    let n2 = cache_a
        .register_parts("nan", nan2, CHECK_BODY)
        .expect("dedup nan2");
    assert_eq!(n1, n2);
}

#[test]
fn owned_icon_coverage_works_without_text_system_init() {
    let owned = OwnedIcon::from_parts("standalone-check", 16.0, CHECK_BODY);
    let expected = icon_coverage(&STATIC_CHECK, 16);
    assert_eq!(owned.coverage(16), expected);
    assert_eq!(owned.coverage_scaled(16, 1.0), expected);
    assert_eq!(icon_coverage_owned(&owned, 16), expected);
    assert_eq!(icon_coverage_owned_scaled(&owned, 16, 1.0), expected);
}
