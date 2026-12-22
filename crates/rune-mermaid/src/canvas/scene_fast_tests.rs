use std::cell::RefCell;
use std::collections::HashMap;

use rune::{Align, Color, El, Shape, TextStyle};

use super::edge::{
    NodeLookupKey, UNIT, fmt_chip_key, lookup_node, node_lookup_key, parse_node_key, resolve_ends,
};
use super::fmt_hover_label_key;
use crate::DiagramStyle;
use crate::canvas::model::{Code, Kind, Label, Piece, Scene, Spot};

fn make_piece(key: &str, kind: Option<Kind>, shape: Shape, analytic: bool) -> Piece {
    Piece {
        key: key.to_owned(),
        kind,
        at: [0.0, 0.0],
        size: [40.0, 20.0],
        shape,
        route: None,
        far: None,
        analytic,
    }
}

fn make_label(text: &str) -> Label {
    Label {
        text: text.to_owned(),
        code: Code::default(),
        at: [4.0, 4.0],
        size: [32.0, 12.0],
        font: TextStyle::new(13.0, 400.0),
        color: Color::WHITE,
        wrap: false,
        align: Align::Center,
    }
}

fn legacy_strip_turned(key: &str) -> (&str, bool) {
    if let Some(base) = key.strip_suffix("|v") {
        return (base, true);
    }
    if let Some((prefix, run)) = key.rsplit_once('~')
        && run.parse::<usize>().is_ok()
        && let Some(base) = prefix.strip_suffix("|v")
    {
        return (base, true);
    }
    (key, false)
}

fn legacy_resolve_ends<'a>(edge_key: &str, nodes: &HashMap<&str, &'a Piece>) -> Option<[&'a Piece; 2]> {
    let (rest, turned) = legacy_strip_turned(edge_key.strip_prefix("e:")?);
    let (a, mut b) = rest.split_once('>')?;
    let node = |id: &str| {
        nodes.get(format!("n:{id}").as_str()).copied().or_else(|| {
            turned
                .then(|| nodes.get(format!("n:{id}|v").as_str()).copied())
                .flatten()
        })
    };
    let from = node(a)?;
    let to = loop {
        if let Some(n) = node(b) {
            break Some(n);
        }
        let Some((id, n)) = b.rsplit_once('~') else { break None };
        if n.parse::<usize>().is_err() {
            break None;
        }
        b = id;
    }?;
    Some([from, to])
}

fn assert_resolve_parity(pieces: &[Piece], edge_key: &str, expected: Option<[&str; 2]>) {
    let legacy: HashMap<&str, &Piece> = pieces.iter().map(|p| (p.key.as_str(), p)).collect();
    let borrowed: HashMap<NodeLookupKey<'_>, &Piece> = pieces
        .iter()
        .map(|p| (node_lookup_key(p.key.as_str()), p))
        .collect();
    let want = legacy_resolve_ends(edge_key, &legacy).map(|[a, b]| [a.key.as_str(), b.key.as_str()]);
    let got = resolve_ends(edge_key, &borrowed).map(|[a, b]| [a.key.as_str(), b.key.as_str()]);
    assert_eq!(want, expected, "legacy mismatch for {edge_key}");
    assert_eq!(got, want, "borrowed mismatch for {edge_key}");
}

fn collect_keys_and_texts(node: &El, keys: &mut Vec<String>, texts: &mut Vec<(String, String)>) {
    if let Some(k) = node.key_ref() {
        keys.push(k.to_owned());
        if let Some(spec) = node.text.as_deref() {
            texts.push((k.to_owned(), spec.content.as_str().to_owned()));
        }
    }
    for child in &node.children {
        collect_keys_and_texts(child, keys, texts);
    }
}

#[test]
fn parse_node_key_and_lookup_preserve_literal_turned_suffix_and_raw_keys() {
    assert_eq!(parse_node_key(""), None);
    assert_eq!(parse_node_key("A"), None);
    assert_eq!(parse_node_key("e:A"), None);
    assert_eq!(parse_node_key("n:"), Some(("", false)));
    assert_eq!(parse_node_key("n:|v"), Some(("", true)));
    assert_eq!(parse_node_key("n:A"), Some(("A", false)));
    assert_eq!(parse_node_key("n:A|v"), Some(("A", true)));
    assert_eq!(parse_node_key("n:foo|v|v"), Some(("foo|v", true)));
    assert_eq!(node_lookup_key("raw"), NodeLookupKey::Raw("raw"));

    let plain_v = make_piece("n:foo|v", Some(Kind::Node), Shape::new(), false);
    let turned_v = make_piece("n:foo|v|v", Some(Kind::Node), Shape::new(), false);
    let raw = make_piece("raw", Some(Kind::Node), Shape::new(), false);

    let only_plain_v: HashMap<NodeLookupKey<'_>, &Piece> = [&plain_v, &raw]
        .into_iter()
        .map(|p| (node_lookup_key(p.key.as_str()), p))
        .collect();
    assert_eq!(lookup_node(&only_plain_v, "foo|v", false).map(|p| p.key.as_str()), Some("n:foo|v"));
    assert_eq!(lookup_node(&only_plain_v, "foo", false), None);
    assert_eq!(lookup_node(&only_plain_v, "foo", true).map(|p| p.key.as_str()), Some("n:foo|v"));
    assert_eq!(lookup_node(&only_plain_v, "raw", true), None);
    assert_eq!(only_plain_v.get(&node_lookup_key("raw")).map(|p| p.key.as_str()), Some("raw"));

    let only_double_v: HashMap<NodeLookupKey<'_>, &Piece> =
        [(node_lookup_key(turned_v.key.as_str()), &turned_v)].into_iter().collect();
    assert_eq!(lookup_node(&only_double_v, "foo|v", false), None);
    assert_eq!(lookup_node(&only_double_v, "foo|v", true).map(|p| p.key.as_str()), Some("n:foo|v|v"));

    let both: HashMap<NodeLookupKey<'_>, &Piece> = [&plain_v, &turned_v]
        .into_iter()
        .map(|p| (node_lookup_key(p.key.as_str()), p))
        .collect();
    assert_eq!(lookup_node(&both, "foo|v", true).map(|p| p.key.as_str()), Some("n:foo|v"));
}

#[test]
fn resolve_ends_matches_legacy_for_parallel_turned_tilde_and_literal_v_ids() {
    let pieces: Vec<Piece> = [
        "n:A",
        "n:B",
        "n:foo|v",
        "n:node",
        "n:node~alpha",
        "n:node~1",
    ]
    .into_iter()
    .map(|k| make_piece(k, Some(Kind::Node), Shape::new(), false))
    .collect();

    assert_resolve_parity(&pieces, "e:A>B", Some(["n:A", "n:B"]));
    assert_resolve_parity(&pieces, "e:A>B|v", Some(["n:A", "n:B"]));
    assert_resolve_parity(&pieces, "e:A>B|v~2", Some(["n:A", "n:B"]));
    assert_resolve_parity(&pieces, "e:A>B~+1", Some(["n:A", "n:B"]));
    assert_resolve_parity(&pieces, "e:A>B~foo", None);
    assert_resolve_parity(&pieces, "e:foo|v>B", Some(["n:foo|v", "n:B"]));
    assert_resolve_parity(&pieces, "e:A>node~alpha", Some(["n:A", "n:node~alpha"]));
    assert_resolve_parity(&pieces, "e:A>node~1", Some(["n:A", "n:node~1"]));
    assert_resolve_parity(&pieces, "e:A>node~1~2", Some(["n:A", "n:node~1"]));
    assert_resolve_parity(&pieces, "e:A>node~2", Some(["n:A", "n:node"]));
    assert_resolve_parity(&pieces, "n:A>B", None);
    assert_resolve_parity(&pieces, "e:noarrow", None);
    for run in 1..=12usize {
        let edge_key = format!("e:A>B~{run}");
        assert_resolve_parity(&pieces, &edge_key, Some(["n:A", "n:B"]));
    }

    let turned_only: Vec<Piece> = ["n:A|v", "n:B|v"]
        .into_iter()
        .map(|k| make_piece(k, Some(Kind::Node), Shape::new(), false))
        .collect();
    assert_resolve_parity(&turned_only, "e:A>B|v~2", Some(["n:A|v", "n:B|v"]));
    assert_resolve_parity(&turned_only, "e:A>B", None);
}

#[test]
fn fmt_hover_label_key_and_chip_key_boundaries() {
    let mut hbuf = [0u8; 24];
    for idx in [0usize, 1, 9, 10, 999, 123_456, usize::MAX] {
        assert_eq!(fmt_hover_label_key(idx, &mut hbuf), format!("t{idx}").as_str());
    }

    let mut cbuf = [0u8; 32];
    for len in [0usize, 1, 26, 27, 28, 29, 30] {
        let key = "k".repeat(len);
        let got = fmt_chip_key(&key, &mut cbuf);
        if len <= 27 {
            assert_eq!(got, Some(format!("{key}.chip").as_str()), "len={len}");
        } else {
            assert_eq!(got, None, "len={len}");
        }
    }
    let utf8_26 = "é".repeat(13);
    assert_eq!(fmt_chip_key(&utf8_26, &mut cbuf), Some(format!("{utf8_26}.chip").as_str()));
    let utf8_28 = "é".repeat(14);
    assert_eq!(fmt_chip_key(&utf8_28, &mut cbuf), None);
}

#[test]
fn scene_el_and_drawing_preserve_element_keys_and_chip_boundaries() {
    let style = DiagramStyle::neutral(true);
    let fill_tri = || Shape::new().fill([[0.0, 0.0], [10.0, 0.0], [5.0, 5.0]], Color::WHITE);
    let backed = Shape::new()
        .fill([[0.0, 0.0], [20.0, 0.0], [20.0, 10.0]], Color { r: 0.2, g: 0.3, b: 0.4, a: 1.0 })
        .stroke([[0.0, 0.0], [20.0, 0.0]], 1.0, Color::WHITE);
    let long_id = "node_with_a_key_longer_than_twenty_two_bytes";
    let long_node = format!("n:{long_id}");
    let long_label_key = format!("{long_node}.t0");
    let linked_edge = format!("e:foo|v>{long_id}");
    let linked_edge_label = format!("{linked_edge}.t0");
    let long_text = "label text exceeding twenty-two inline bytes";

    let mut pieces = vec![
        make_piece("n:foo|v", Some(Kind::Node), backed, true),
        make_piece(&long_node, Some(Kind::Node), Shape::new(), false),
        make_piece(&linked_edge, Some(Kind::Edge), fill_tri(), false),
    ];
    let mut labels = vec![make_label("short"), make_label(long_text), make_label("linked")];
    let mut label_keys = vec![
        ("n:foo|v.t0".to_owned(), Some(Kind::Node)),
        (long_label_key.clone(), Some(Kind::Node)),
        (linked_edge_label.clone(), Some(Kind::Edge)),
    ];
    let mut expected_chips = Vec::new();
    for len in 26..=30usize {
        let edge_key = format!("e:{}", "x".repeat(len - 5));
        let label_key = format!("{edge_key}.t0");
        assert_eq!(label_key.len(), len);
        let mut edge = make_piece(&edge_key, Some(Kind::Edge), fill_tri(), false);
        edge.far = Some(0..0);
        pieces.push(edge);
        labels.push(make_label("edge"));
        label_keys.push((label_key.clone(), Some(Kind::Edge)));
        expected_chips.push(format!("{label_key}.chip"));
    }

    let scene = Scene {
        turned: false,
        title: Some("Diagram title longer than inline threshold".to_owned()),
        title_size: Some([120.0, 18.0]),
        size: [200.0, 100.0],
        full: [250.0, 125.0],
        scale: 0.8,
        pieces,
        labels,
        label_keys,
        hovers: vec![Spot {
            key: "hover:n:foo|v_extended_key_past_22b".to_owned(),
            rect: [0.0, 0.0, 40.0, 20.0],
            lit: Shape::new(),
            labels: vec![0, 1],
        }],
        lit: Color::WHITE,
        pill: Color::WHITE,
        ops: Vec::new(),
        ops_offset: [0.0, 0.0],
    };

    for streaming in [false, true] {
        let mut keys = Vec::new();
        let mut texts = Vec::new();
        collect_keys_and_texts(&scene.el(&style, streaming), &mut keys, &mut texts);
        for want in [
            "title",
            "diagram",
            "fit",
            UNIT,
            "n:foo|v",
            long_node.as_str(),
            "n:foo|v.t0",
            long_label_key.as_str(),
            linked_edge.as_str(),
            linked_edge_label.as_str(),
            "hover:n:foo|v_extended_key_past_22b",
            "lit",
            "t0",
            "t1",
        ] {
            assert!(keys.iter().any(|k| k == want), "streaming={streaming} missing {want}: {keys:?}");
        }
        for chip in &expected_chips {
            assert!(keys.contains(chip), "streaming={streaming} missing chip {chip}");
        }
        assert!(texts.iter().any(|(k, v)| k == "title" && v == "Diagram title longer than inline threshold"));
        let linked_chip = format!("{linked_edge_label}.chip");
        assert!(keys.contains(&linked_chip));
        assert!(texts.iter().any(|(k, v)| k.as_str() == long_label_key.as_str() && v.as_str() == long_text));
        assert!(texts.iter().any(|(k, v)| k == "t1" && v == long_text));
    }

    let seen_marks = RefCell::new(Vec::new());
    let marks = |k: &str| -> Vec<rune::TextHighlight> {
        seen_marks.borrow_mut().push(k.to_owned());
        Vec::new()
    };
    let (drawing_el, drawing_size) = scene.drawing(&style, Some(&marks));
    let mut dkeys = Vec::new();
    let mut dtexts = Vec::new();
    collect_keys_and_texts(&drawing_el, &mut dkeys, &mut dtexts);
    assert!(dkeys.iter().any(|k| k == "title") && dkeys.iter().any(|k| k == "n:foo|v"));
    assert!(dtexts.iter().any(|(k, v)| k == "title" && v == "Diagram title longer than inline threshold"));
    assert!(!dkeys.iter().any(|k| k == UNIT), "drawing must not emit {UNIT}");
    assert!(expected_chips.iter().all(|c| !dkeys.contains(c)), "drawing must not emit chips");
    assert!(drawing_size[0] >= scene.size[0] && drawing_size[1] > scene.size[1]);
    assert!(seen_marks.borrow().iter().any(|k| k == "title"));
    assert!(seen_marks.borrow().iter().any(|k| k == "n:foo|v.t0"));
}
