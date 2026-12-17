use rune::{Color, Cx, El, Env, Runtime, TextStyle, col};

use super::*;

fn by_path<'a>(els: &'a [rune::ElementInfo], suffix: &str) -> &'a rune::ElementInfo {
    els.iter()
        .find(|e| e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("missing element ending with {suffix:?}"))
}

#[test]
fn callout_description_font_style_alias_color_and_wrap_anywhere() {
    const CUSTOM_INK: Color = Color { r: 0.72, g: 0.42, b: 0.88, a: 1.0 };
    // No `/` or `-` so UAX #14 default `.wrap()` keeps this token on one line while `.wrap_anywhere()` breaks it.
    const LONG_TOKEN: &str =
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855e3b0c44298fc1c149afbf4c8996fb924";

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let custom_font = TextStyle::new(11.0, 600.0).lh(15.0);
        col()
            .w(200.0)
            .gap(8.0)
            .child(
                Callout::info()
                    .title(LONG_TOKEN)
                    .description(LONG_TOKEN)
                    .build(&k)
                    .key("default"),
            )
            .child(
                Callout::warning()
                    .title(LONG_TOKEN)
                    .description(LONG_TOKEN)
                    .description_font(custom_font)
                    .description_color(CUSTOM_INK)
                    .wrap_anywhere()
                    .build(&k)
                    .key("styled-font"),
            )
            .child(
                Callout::neutral()
                    .description("Alias check")
                    .description_style(custom_font)
                    .build(&k)
                    .key("styled-alias"),
            )
    }

    let k = Kit::neutral(true);
    let mut rt = Runtime::new((), view, (220.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();

    let def_title = by_path(&els, "default/body/title");
    let def_desc = by_path(&els, "default/body/description");
    let font_title = by_path(&els, "styled-font/body/title");
    let font_desc = by_path(&els, "styled-font/body/description");
    let alias_desc = by_path(&els, "styled-alias/body/description");

    // Defaults remain k.ty.ui and k.c.text_base.
    assert_eq!(def_desc.text_color, Some(k.c.text_base));
    let def_style = def_desc.text_style.as_ref().expect("default description text_style");
    assert!((def_style.size - k.ty.ui.size).abs() < 0.01);

    // description_font and description_style alias apply the custom TextStyle; description_color applies ink.
    assert_eq!(font_desc.text_color, Some(CUSTOM_INK));
    for node in [font_desc, alias_desc] {
        let st = node.text_style.as_ref().expect("custom description text_style");
        assert!((st.size - 11.0).abs() < 0.01);
        assert!((st.weight - 600.0).abs() < 0.01);
        assert!((st.line_height - 15.0).abs() < 0.01);
    }

    // wrap_anywhere wraps unbroken tokens onto multiple lines for both title and description.
    assert!(
        font_title.rect[3] > def_title.rect[3] * 1.5,
        "wrap_anywhere should wrap long title token: default={:?} wrapped={:?}",
        def_title.rect,
        font_title.rect,
    );
    assert!(
        font_desc.rect[3] > def_desc.rect[3] * 1.5,
        "wrap_anywhere should wrap long description token: default={:?} wrapped={:?}",
        def_desc.rect,
        font_desc.rect,
    );
}