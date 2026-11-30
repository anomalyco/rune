use super::*;

fn cls(src: &str) -> ClassDiagram {
    match crate::parse(src).map(|p| p.diagram) {
        Some(crate::Diagram::Class(c)) => c,
        _ => panic!("not a class diagram: {src:?}"),
    }
}

#[test]
fn classes_members_stereotypes_namespaces_and_relations() {
    let c = cls(
        "classDiagram\n\
         direction LR\n\
         namespace core {\n\
           class Runtime~S~ {\n\
             <<struct>>\n\
             +S state\n\
             +Scene motion\n\
             +frame(dt: f64)\n\
             +update(f)\n\
           }\n\
           class El {\n\
             +key(k)\n\
             +child(el)\n\
           }\n\
         }\n\
         Runtime \"1\" *-- \"*\" El : builds\n\
         Widget <|.. Button : implements\n\
         style Runtime fill:#dcf5dc",
    );
    assert_eq!(c.dir, Dir::Right);
    assert_eq!(c.namespaces.len(), 1);
    assert_eq!(c.namespaces[0].title, "core");
    let rt = c.classes.iter().find(|n| n.id == "Runtime").unwrap();
    assert_eq!(rt.label, "Runtime<S>");
    assert_eq!(rt.stereo.as_deref(), Some("struct"));
    assert_eq!(rt.fields.len(), 2);
    assert_eq!(rt.methods.len(), 2);
    assert!(rt.style.fill.is_some());
    assert_eq!(c.edges.len(), 2);
    assert_eq!(c.edges[0].start, Head::DiamondFilled);
    assert_eq!(c.edges[1].start, Head::OpenTriangle);
    let paint = DiagramStyle::neutral(true);
    assert!(draw(&c, &paint, None).is_some());
}

#[test]
fn only_sources_where_nothing_reads_are_rejected() {
    for src in ["classDiagram", "classDiagram\n}", "classDiagram\njust garbage words here"] {
        assert!(crate::parse(src).is_none(), "{src:?}");
    }
}

#[test]
fn a_statement_that_does_not_read_is_skipped_with_its_body() {
    let c = cls("classDiagram\nclass Open {\n  +x");
    assert_eq!(c.classes[0].fields, ["+x"], "an open class body closes at the end");
    let c = cls("classDiagram\njust garbage words here\nclass Bad<<x {\n  +y\n}\nA --> B");
    let ids: Vec<&str> = c.classes.iter().map(|k| k.id.as_str()).collect();
    assert_eq!((ids, c.edges.len()), (vec!["A", "B"], 1));
}

#[test]
fn a_skipped_block_skips_the_blocks_inside_it() {
    // Namespaces don't nest: `inner` is skipped whole, class body included, and its `}` doesn't
    // close `outer`.
    let c = cls("classDiagram\nnamespace outer {\n  namespace inner {\n    class Hidden {\n      +x\n    }\n  }\n  class Kept\n}");
    let ids: Vec<&str> = c.classes.iter().map(|k| k.id.as_str()).collect();
    assert_eq!(ids, ["Kept"]);
    assert_eq!(c.classes[0].namespace, Some(0), "still inside outer");
}

#[test]
fn a_name_ending_in_one_tilde_is_skipped_not_sliced() {
    // `A~` has nothing between its tildes to read as a generic, so the name is no name and the
    // statement is skipped like any other that doesn't read: no inverted `&raw[2..1]`.
    assert!(crate::parse("classDiagram\nclass A~").is_none());
    assert!(!crate::supported("classDiagram\nclass A~"));
    assert!(!crate::supported("classDiagram\nclass ~"));
    assert_eq!(cls("classDiagram\nclass A~~").classes[0].label, "A<>", "an empty generic reads as it always did");
    let c = cls("classDiagram\nclass A~\nclass A~T~\nA~ --> B\nB --> C");
    let ids: Vec<(&str, &str)> = c.classes.iter().map(|k| (k.id.as_str(), k.label.as_str())).collect();
    assert_eq!(ids, [("A", "A<T>"), ("B", "B"), ("C", "C")], "bad statements are skipped and the rest still reads");
    assert_eq!(c.edges.len(), 1);
}

#[test]
fn every_prefix_draws_or_falls_back_without_panicking() {
    crate::tests::assert_prefixes_never_panic(
        "classDiagram\n  class A {\n    +i32 x\n    +run()\n  }\n  A --> B : calls",
        false,
    );
}
