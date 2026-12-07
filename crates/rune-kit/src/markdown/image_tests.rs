use super::*;

#[test]
fn missing_image_glyph_leaves_six_points_before_alt_text() {
    fn view(_: &(), _: &mut rune::Cx<()>) -> El {
        Markdown::new("![Drawn diagram](missing.png)").build(&crate::Kit::neutral(true))
    }
    let mut rt = rune::Runtime::new((), view, (400.0, 200.0), rune::Env::default());
    rt.frame(0.0);
    let elements = rt.elements();
    let image = elements.iter().find(|e| e.role == "image" && e.label.as_deref() == Some("Drawn diagram")).unwrap();
    let label = elements.iter().find(|e| e.text.as_deref() == Some("Drawn diagram")).unwrap();
    assert_eq!(label.rect[0] - image.rect[0], 16.0 + 6.0);
}
