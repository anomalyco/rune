use super::*;
use crate::tooling::AppSpec;

#[test]
fn capture_app_includes_base_css_counts_omitted_nodes_and_preserves_wide_only_nodes() {
    struct FormState {
        label: &'static str,
        plain: crate::TextEdit,
        secret: crate::TextEdit,
    }

    fn view(s: &FormState, cx: &mut crate::Cx<FormState>) -> crate::El {
        let width = cx.window_size().0;
        let mut root = crate::el()
            .key("root")
            .size(width, 200.0)
            .child(crate::text(s.label).key("title"))
            .child(
                crate::text_input(&s.plain, crate::tok::type_::BODY)
                    .key("plain")
                    .single_line()
                    .w(120.0),
            )
            .child(
                crate::text_input(&s.secret, crate::tok::type_::BODY)
                    .key("secret")
                    .single_line()
                    .w(120.0),
            );
        if width >= 900.0 {
            root = root.child(crate::text("desktop-only-sidebar").key("sidebar"));
        }
        root
    }

    let widths = [320, 480, 640, 768, 960, 1120, 1280];
    let spec_head = AppSpec::new(
        "story",
        (320.0, 200.0),
        || FormState {
            label: "after-heading",
            plain: crate::TextEdit::new("hello"),
            secret: crate::TextEdit::new("top-secret").secure(),
        },
        view,
    );

    let head = capture_app(
        crate::App::new(spec_head),
        None,
        &widths,
        Some(200),
        2.0,
        PreviewTheme::Dark,
    )
    .unwrap();

    assert_eq!(head.viewports.len(), 7);
    assert!(!head.viewports[0].html.contains("desktop-only-sidebar"));
    assert!(head.viewports[6].html.contains("desktop-only-sidebar"));
    assert!(head.viewports[0].css.contains("--rune-sans:"));
    assert!(head.viewports[0].css.contains("body{margin:0}"));
    assert_eq!(head.viewports[0].omitted_input_nodes, 1);
    assert_eq!(head.viewports[0].omitted_secure_nodes, 1);

    let mut opts = CaptureOptions::new("layout/responsive-sidebar");
    opts.widths = widths.to_vec();
    let bundle = build_story_bundle(opts, head, None, None).unwrap();
    assert_eq!(bundle.manifest.viewport_widths, widths.to_vec());
    assert_eq!(bundle.manifest.viewports[0].omitted_input_nodes, 1);
    assert_eq!(bundle.manifest.viewports[0].omitted_secure_nodes, 1);
}
