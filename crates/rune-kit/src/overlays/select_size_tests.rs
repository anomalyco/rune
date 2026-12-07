use rune::{Cx, El, Env, Runtime, col, icon};

use super::{Select, SelectAppearance};
use crate::{Button, ButtonMetrics, BySize, ControlSize, Dialog, Kit, SelectMetrics, glyphs, root};

const SIZES: [(ControlSize, &str, f32); 5] = [
    (ControlSize::Mini, "mini", 16.0),
    (ControlSize::Small, "small", 20.0),
    (ControlSize::Regular, "regular", 24.0),
    (ControlSize::Large, "large", 28.0),
    (ControlSize::ExtraLarge, "xl", 36.0),
];

fn find_el<S>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing live element `{key}`"))
}

fn find_under<S>(rt: &Runtime<S>, ancestor_key: &str, key: &str) -> rune::ElementInfo {
    let prefix = format!("{}/", find_el(rt, ancestor_key).path);
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && e.path.starts_with(&prefix) && !e.exiting)
        .unwrap_or_else(|| panic!("missing `{key}` under `{ancestor_key}`"))
}

#[test]
fn control_size_scales_inline_and_field_heights_and_keeps_defaults() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut c = col().items_start().gap(4.0);
        c = c
            .child(
                Select::new("inline-default", &["Alpha", "Beta"])
                    .current(Some("Alpha"))
                    .icon(&glyphs::SEARCH)
                    .build(&k, &mut layer),
            )
            .child(
                Select::new("field-default", &["Alpha", "Beta"])
                    .appearance(SelectAppearance::Field)
                    .current(Some("Alpha"))
                    .icon(&glyphs::SEARCH)
                    .build(&k, &mut layer),
            )
            .child(
                Select::new("inline-trigger", &["Alpha"])
                    .current(Some("Alpha"))
                    .control_size(ControlSize::Small)
                    .trigger(&k),
            )
            .child(
                Select::new("field-build-trigger", &["Alpha"])
                    .appearance(SelectAppearance::Field)
                    .current(Some("Alpha"))
                    .control_size(ControlSize::Mini)
                    .build_trigger(&k),
            );
        for (size, name, _) in SIZES {
            c = c
                .child(
                    Select::new(format!("inline-{name}"), &["Alpha", "Beta"])
                        .current(Some("Alpha"))
                        .icon(&glyphs::SEARCH)
                        .control_size(size)
                        .build(&k, &mut layer),
                )
                .child(
                    Select::new(format!("field-{name}"), &["Alpha", "Beta"])
                        .appearance(SelectAppearance::Field)
                        .current(Some("Alpha"))
                        .icon(&glyphs::SEARCH)
                        .control_size(size)
                        .build(&k, &mut layer),
                )
                .child(Button::new("Btn").control_size(size).build(&k).key(format!("btn-{name}")));
        }
        root(c, layer)
    }

    let mut rt = Runtime::new((), view, (480.0, 900.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Unset control_size keeps backward-compatible heights and matches Regular (Inline) / Large (Field).
    let inline_def = find_el(&rt, "inline-default-trigger");
    let inline_reg = find_el(&rt, "inline-regular-trigger");
    assert_eq!(inline_def.rect[3], 24.0);
    assert_eq!(inline_def.rect[2], inline_reg.rect[2]);
    assert_eq!(inline_def.rect[3], inline_reg.rect[3]);
    assert_eq!(inline_def.radius, inline_reg.radius);

    let field_def = find_el(&rt, "field-default-trigger");
    let field_lg = find_el(&rt, "field-large-trigger");
    assert_eq!(field_def.rect[3], 28.0);
    assert_eq!(field_def.rect[2], field_lg.rect[2]);
    assert_eq!(field_def.rect[3], field_lg.rect[3]);
    assert_eq!(field_def.radius, field_lg.radius);

    // Split/standalone trigger builders honour control_size too.
    assert_eq!(find_el(&rt, "inline-trigger-trigger").rect[3], 20.0);
    assert_eq!(find_el(&rt, "field-build-trigger-trigger").rect[3], 16.0);

    let mut inline_widths = Vec::new();
    for (size, name, expected_h) in SIZES {
        let btn_h = find_el(&rt, &format!("btn-{name}")).rect[3];
        let inl = find_el(&rt, &format!("inline-{name}-trigger"));
        let fld = find_el(&rt, &format!("field-{name}-trigger"));
        assert_eq!(inl.rect[3], expected_h, "inline {size:?} height");
        assert_eq!(fld.rect[3], expected_h, "field {size:?} height");
        assert_eq!(inl.rect[3], btn_h, "inline {size:?} aligns with Button");
        assert_eq!(fld.rect[3], btn_h, "field {size:?} aligns with Button");
        inline_widths.push(inl.rect[2]);

        let expected_icon = match size {
            ControlSize::Mini => 10.0,
            ControlSize::Small => 12.0,
            ControlSize::Regular | ControlSize::Large => 14.0,
            ControlSize::ExtraLarge => 16.0,
        };
        let expected_chev = match size {
            ControlSize::Mini => 12.0,
            ControlSize::Small => 14.0,
            ControlSize::Regular | ControlSize::Large | ControlSize::ExtraLarge => 16.0,
        };
        assert_eq!(find_under(&rt, &format!("inline-{name}-trigger"), "icon").rect[3], expected_icon);
        assert_eq!(find_under(&rt, &format!("field-{name}-trigger"), "icon").rect[3], expected_icon);
        let inl_chev = find_under(&rt, &format!("inline-{name}-trigger"), "chevron").rect[3];
        let fld_chev = find_under(&rt, &format!("field-{name}-trigger"), "chevron").rect[3];
        assert_eq!(inl_chev, expected_chev, "inline {size:?} chevron");
        assert_eq!(fld_chev, expected_chev, "field {size:?} chevron");
        assert!(inl_chev <= inl.rect[3] && fld_chev <= fld.rect[3], "chevron fits inside {size:?}");
    }
    assert!(
        inline_widths.windows(2).all(|w| w[0] < w[1]),
        "inline trigger widths grow across ControlSize: {inline_widths:?}"
    );
}

#[test]
fn control_size_interacts_cleanly_with_text_scale_and_theme_metrics() {
    fn view(scale: &f32, _: &mut Cx<f32>) -> El {
        let k = Kit::neutral(true).with_text_scale(*scale);
        let mut c = col().items_start().gap(2.0);
        for (size, name, _) in SIZES {
            c = c
                .child(
                    Select::new(format!("inl-{name}"), &["Item"])
                        .current(Some("Item"))
                        .icon(&glyphs::SEARCH)
                        .control_size(size)
                        .trigger(&k),
                )
                .child(
                    Select::new(format!("fld-{name}"), &["Item"])
                        .appearance(SelectAppearance::Field)
                        .current(Some("Item"))
                        .icon(&glyphs::SEARCH)
                        .control_size(size)
                        .trigger(&k),
                );
        }
        c.child(Select::new("def-inl", &["Item"]).current(Some("Item")).trigger(&k)).child(
            Select::new("def-fld", &["Item"])
                .appearance(SelectAppearance::Field)
                .current(Some("Item"))
                .trigger(&k),
        )
    }

    for scale in [0.5_f32, 1.0, 1.5, 2.0] {
        let mut rt = Runtime::new(scale, view, (600.0, 1200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(find_el(&rt, "def-inl-trigger").rect[3], 24.0 * scale);
        assert_eq!(find_el(&rt, "def-fld-trigger").rect[3], 28.0 * scale);
        for (_, name, base_h) in SIZES {
            assert_eq!(find_el(&rt, &format!("inl-{name}-trigger")).rect[3], base_h * scale);
            assert_eq!(find_el(&rt, &format!("fld-{name}-trigger")).rect[3], base_h * scale);
        }
        assert_eq!(find_under(&rt, "inl-mini-trigger", "icon").rect[3], 10.0 * scale);
        assert_eq!(find_under(&rt, "inl-mini-trigger", "chevron").rect[3], 12.0 * scale);
        assert_eq!(find_under(&rt, "fld-xl-trigger", "icon").rect[3], 16.0 * scale);
        assert_eq!(find_under(&rt, "fld-xl-trigger", "chevron").rect[3], 16.0 * scale);
    }

    // Custom Kit::metrics.button scales explicit control_size without shifting unset defaults,
    // and compact sizes clamp oversized SelectMetrics chevrons while preserving smaller ones.
    fn themed_view(_: &(), _: &mut Cx<()>) -> El {
        let mut k = Kit::neutral(true);
        let m = |height| ButtonMetrics { height, padding_x: 10.0, radius: 6.0, icon: 16.0 };
        k.metrics.button =
            Some(BySize { mini: m(18.0), small: m(22.0), regular: m(26.0), large: m(30.0), extra_large: m(40.0) });
        k.metrics.select = Some(SelectMetrics { chevron: 18.0, chevron_box: 22.0 });
        let mut k_small_chev = k.clone();
        k_small_chev.metrics.select = Some(SelectMetrics { chevron: 9.0, chevron_box: 12.0 });
        col()
            .items_start()
            .child(Select::new("unset-inl", &["A"]).trigger(&k))
            .child(Select::new("unset-fld", &["A"]).appearance(SelectAppearance::Field).trigger(&k))
            .child(Select::new("themed-sm", &["A"]).control_size(ControlSize::Small).trigger(&k))
            .child(
                Select::new("themed-mini", &["A"])
                    .appearance(SelectAppearance::Field)
                    .control_size(ControlSize::Mini)
                    .trigger(&k),
            )
            .child(
                Select::new("small-chev-mini", &["A"])
                    .appearance(SelectAppearance::Field)
                    .control_size(ControlSize::Mini)
                    .trigger(&k_small_chev),
            )
            .child(
                Select::new("themed-reg", &["A"])
                    .appearance(SelectAppearance::Field)
                    .control_size(ControlSize::Regular)
                    .trigger(&k),
            )
    }

    let mut rt = Runtime::new((), themed_view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(find_el(&rt, "unset-inl-trigger").rect[3], 24.0);
    assert_eq!(find_el(&rt, "unset-fld-trigger").rect[3], 28.0);
    assert_eq!(find_el(&rt, "themed-sm-trigger").rect[3], 22.0);
    assert_eq!(find_el(&rt, "themed-mini-trigger").rect[3], 18.0);
    assert_eq!(find_under(&rt, "themed-mini-trigger", "chevron").rect[3], 12.0);
    assert_eq!(find_under(&rt, "small-chev-mini-trigger", "chevron").rect[3], 9.0);
    assert_eq!(find_under(&rt, "themed-reg-trigger", "chevron").rect[3], 18.0);
}

#[test]
fn resize_grip_glyph_is_public_and_shared_with_dialog() {
    let grip = &glyphs::RESIZE_GRIP;
    assert_eq!(grip.name, "kit-dialog-resize-grip");
    assert_eq!(grip.view, 16.0);
    assert!(grip.body.contains("M5.5 13L13 5.5") && grip.body.contains("M9.5 13L13 9.5"));

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        Dialog::new("dlg", "Resizable")
            .open(true)
            .resizable([320.0, 240.0], |_: &mut (), sz| sz)
            .build(&k, &mut layer);
        root(col().items_start().child(icon(&glyphs::RESIZE_GRIP, 16.0).key("standalone-grip")), layer)
    }

    let mut rt = Runtime::new((), view, (640.0, 480.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let standalone = find_el(&rt, "standalone-grip");
    let dialog_resize = find_el(&rt, "resize");
    assert_eq!((standalone.rect[2], standalone.rect[3]), (16.0, 16.0));
    assert_eq!((dialog_resize.rect[2], dialog_resize.rect[3]), (16.0, 16.0));
}
