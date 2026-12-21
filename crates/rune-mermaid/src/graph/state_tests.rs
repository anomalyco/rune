use super::*;

fn state(src: &str) -> StateDiagram {
    match crate::parse(src).map(|p| p.diagram) {
        Some(crate::Diagram::State(s)) => s,
        _ => panic!("not a state diagram: {src:?}"),
    }
}

#[test]
fn transitions_pseudostates_descriptions_and_composites() {
    let s = state(
        "stateDiagram-v2\n\
         direction LR\n\
         [*] --> Queued\n\
         state \"In flight\" as Working {\n\
           Queued --> Applying : turn starts\n\
           Applying --> Check\n\
           state Check <<choice>>\n\
           Check --> Applied : commit landed\n\
           Check --> Unapplied : stalled\n\
         }\n\
         Applied : Card moves to Review\n\
         Applied --> [*]",
    );
    assert_eq!(s.dir, Dir::Right);
    assert_eq!(s.composites.len(), 1);
    assert_eq!(s.composites[0].title, "In flight");
    assert!(s.states.iter().any(|st| st.kind == StateKind::Start));
    assert!(s.states.iter().any(|st| st.kind == StateKind::End));
    assert!(s.states.iter().any(|st| st.id == "Check" && st.kind == StateKind::Choice));
    assert_eq!(s.states.iter().find(|st| st.id == "Applied").unwrap().desc, vec!["Card moves to Review"]);
    let paint = DiagramStyle::neutral(true);
    assert!(draw(&s, &paint, None).is_some());
}

#[test]
fn notes_sit_beside_their_state_on_a_dotted_line() {
    let s = state("stateDiagram-v2\n  Idle --> Busy\n  note right of Idle : waits here\n  note left of Busy\n    does the work\n    then stops\n  end note");
    let notes: Vec<&str> = s.states.iter().filter(|st| st.kind == StateKind::Note).map(|st| st.label.as_str()).collect();
    assert_eq!(notes, ["waits here", "does the work\nthen stops"]);
    let dotted: Vec<(&str, &str)> =
        s.edges.iter().filter(|e| e.line == Line::Dotted).map(|e| (s.states[e.from].id.as_str(), s.states[e.to].id.as_str())).collect();
    assert_eq!(dotted.len(), 2);
    assert_eq!(dotted[0].0, "Idle", "a right note follows its state");
    assert_eq!(dotted[1].1, "Busy", "a left note comes before it");
    assert!(s.edges.iter().filter(|e| e.line == Line::Dotted).all(|e| e.end == Head::None));
    assert!(draw(&s, &DiagramStyle::neutral(false), None).is_some());
    let open = state("stateDiagram-v2\nnote right of A\n  never closed");
    assert_eq!(open.states.iter().filter(|st| st.kind == StateKind::Note).count(), 1, "a note left open closes at the end");
}

#[test]
fn concurrent_regions_split_a_composite() {
    let s = state(
        "stateDiagram-v2\n  [*] --> Active\n  state Active {\n    [*] --> NumOff\n    NumOff --> NumOn\n    --\n    [*] --> CapsOff\n    CapsOff --> CapsOn\n    --\n    [*] --> ScrollOff\n  }\n  Active --> Done",
    );
    let regions: Vec<usize> = (0..s.composites.len()).filter(|&i| s.composites[i].region).collect();
    assert_eq!(regions.len(), 3);
    assert!(regions.iter().all(|&r| s.composites[r].parent == Some(0)));
    let region_of = |id: &str| s.states.iter().find(|st| st.id == id).unwrap().cluster;
    assert_eq!(region_of("NumOn"), Some(regions[0]));
    assert_eq!(region_of("CapsOn"), Some(regions[1]));
    assert_eq!(region_of("ScrollOff"), Some(regions[2]));
    assert_eq!(region_of("Done"), None, "the closing brace closes the region and the composite");
    assert!(!s.states.iter().any(|st| st.id == "Active"), "the state named before its composite is the composite");
    let id = |i: usize| s.states[i].id.as_str();
    let edges = |line: Line| s.edges.iter().filter(move |e| e.line == line);
    let drawn: Vec<(&str, &str)> = edges(Line::Solid).filter(|e| id(e.to) == "Done").map(|e| (id(e.from), id(e.to))).collect();
    assert_eq!(drawn, [("NumOn", "Done")], "an edge out leaves from the first region's last state");
    let held: Vec<(&str, &str)> = edges(Line::Invisible).filter(|e| id(e.to) == "Done").map(|e| (id(e.from), id(e.to))).collect();
    assert_eq!(held, [("CapsOn", "Done"), ("ScrollOff", "Done")], "the other regions are held above it");
    assert_eq!(edges(Line::Invisible).filter(|e| s.states[e.from].kind == StateKind::Start && s.states[e.from].cluster.is_none()).count(), 2);
    assert!(draw(&s, &DiagramStyle::neutral(true), None).is_some());
    let back = state("stateDiagram-v2\n  [*] --> Busy\n  state Busy {\n    [*] --> A\n    --\n    [*] --> B\n  }\n  Busy --> Check\n  Check --> Busy : retry");
    let held = |s: &StateDiagram| s.edges.iter().filter(|e| e.line == Line::Invisible).count();
    assert_eq!(held(&back), 2, "the entry and the exit hold the second region; the retry back into it holds nothing");
}

#[test]
fn fork_join_and_choice() {
    let s = state("stateDiagram-v2\n  state f <<fork>>\n  state j <<join>>\n  state c <<choice>>\n  [*] --> f\n  f --> A\n  f --> B\n  A --> j\n  B --> j\n  j --> c\n  c --> [*]");
    let kind = |id: &str| s.states.iter().find(|st| st.id == id).unwrap().kind;
    assert_eq!((kind("f"), kind("j"), kind("c")), (StateKind::Bar, StateKind::Bar, StateKind::Choice));
    assert!(draw(&s, &DiagramStyle::neutral(false), None).is_some());
}

#[test]
fn only_sources_where_nothing_reads_are_rejected() {
    for src in ["stateDiagram-v2", "stateDiagram\n}", "stateDiagram-v2\n-->\n--"] {
        assert!(crate::parse(src).is_none(), "{src:?}");
    }
}

#[test]
fn a_statement_that_does_not_read_is_skipped() {
    let s = state("stateDiagram-v2\nstate Open {\n  A --> B");
    assert_eq!((s.states.len(), s.edges.len(), s.composites.len()), (2, 1, 1), "an open composite closes at the end");
    let s = state("stateDiagram-v2\ndirection diagonal\nA --> B");
    assert_eq!((s.dir, s.edges.len()), (Dir::Down, 1));
    let s = state("stateDiagram-v2\nstate \"no id\" {\n  A --> B\n}\nC --> A");
    assert_eq!(s.composites[0].title, "no id");
    assert_eq!(s.states.iter().filter(|st| st.cluster.is_none()).count(), 1, "its closing brace closes the unnamed composite");
    // A block opener that doesn't read is skipped with its body, so its `}` doesn't close the
    // composite around it.
    let s = state("stateDiagram-v2\nstate Outer {\n  state Bad<<x {\n    A --> B\n  }\n  C --> D\n}\nE --> F");
    let cluster = |id: &str| s.states.iter().find(|st| st.id == id).map(|st| st.cluster);
    assert_eq!(cluster("A"), None, "the skipped body adds nothing");
    assert_eq!((cluster("C"), cluster("E")), (Some(Some(0)), Some(None)));
}

#[test]
fn every_prefix_draws_or_falls_back_without_panicking() {
    crate::tests::assert_prefixes_never_panic(
        "stateDiagram-v2\n  [*] --> Idle\n  Idle --> Busy : prompt\n  Busy --> Idle : done\n  Idle --> [*]",
        false,
    );
}

#[test]
fn add_note_reserves_budget_atomically_without_orphan_note_nodes() {
    let new_parser = |max_items: usize| Parser {
        d: StateDiagram {
            title: None,
            dir: Dir::Down,
            states: Vec::new(),
            edges: Vec::new(),
            composites: Vec::new(),
        },
        ids: HashMap::new(),
        composite_ids: HashMap::new(),
        stack: Vec::new(),
        mode: Mode::Reading,
        pseudo_seq: 0,
        descs: 0,
        styles: StyleSheet::default(),
        max_items,
        limit: None,
    };

    // Existing state A (1 item) + note (StateNode + Edge = 2 items) needs max_items >= 3.
    // With max_items = 2 (1 slot free), add_note must fail up front without pushing __note_1.
    let mut p = new_parser(2);
    assert_eq!(p.ensure_state("A"), Some(0));
    assert_eq!(p.add_note("A", Side::Right, "atomic"), None);
    assert_eq!(p.d.states.len(), 1, "failed add_note must not leave an orphan __note_N state");
    assert!(p.d.edges.is_empty());
    assert!(matches!(p.limit, Some(ParseFail::ItemLimit { limit: 2, .. })));

    // Unseen target B + note (target + __note_N + Edge = 3 items) with max_items = 2 must leave 0 items.
    let mut p_new = new_parser(2);
    assert_eq!(p_new.add_note("B", Side::Left, "atomic"), None);
    assert!(p_new.d.states.is_empty(), "failed add_note must not partially insert unseen target");
    assert!(p_new.ids.is_empty());
    assert!(p_new.d.edges.is_empty());

    // Exact-fit max_items = 3 succeeds atomically for unseen target + note + dotted edge.
    let mut p_fit = new_parser(3);
    assert_eq!(p_fit.add_note("B", Side::Left, "ok"), Some(()));
    assert_eq!(p_fit.d.states.len(), 2);
    assert_eq!(p_fit.d.edges.len(), 1);
}

#[test]
fn nested_forward_referenced_composites_keep_valid_endpoints_and_draw() {
    let nested = state(
        "stateDiagram-v2\n  [*] --> Outer\n  state Outer {\n    Inner\n    state Inner {\n      Leaf\n    }\n  }\n  Outer --> Done",
    );
    assert!(!nested.states.iter().any(|st| st.id == "Outer" || st.id == "Inner"));
    assert!(nested.edges.iter().all(|e| e.from < nested.states.len() && e.to < nested.states.len()));
    let entry = nested.edges.iter().find(|e| nested.states[e.from].kind == StateKind::Start).unwrap();
    assert_eq!(nested.states[entry.to].id, "Leaf");
    let exit = nested.edges.iter().find(|e| nested.states[e.to].id == "Done").unwrap();
    assert_eq!(nested.states[exit.from].id, "Leaf");
    assert!(draw(&nested, &DiagramStyle::neutral(true), None).is_some());

    let empty_inner = state(
        "stateDiagram-v2\n  [*] --> Outer\n  state Outer {\n    Inner\n    state Inner {\n    }\n  }",
    );
    assert!(empty_inner.states.iter().any(|st| st.id == "Outer"));
    assert!(empty_inner.states.iter().any(|st| st.id == "Inner"));
    assert!(empty_inner.edges.iter().all(|e| e.from < empty_inner.states.len() && e.to < empty_inner.states.len()));
    let to_outer = empty_inner.edges.iter().find(|e| empty_inner.states[e.from].kind == StateKind::Start).unwrap();
    assert_eq!(empty_inner.states[to_outer.to].id, "Outer");
    assert!(draw(&empty_inner, &DiagramStyle::neutral(true), None).is_some());

    let mutual = state(
        "stateDiagram-v2\n  Start --> A\n  state A {\n    B\n  }\n  state B {\n    A\n  }",
    );
    assert!(mutual.states.iter().any(|st| st.id == "A"));
    assert!(mutual.states.iter().any(|st| st.id == "B"));
    assert!(mutual.edges.iter().all(|e| e.from < mutual.states.len() && e.to < mutual.states.len()));
    assert_eq!(mutual.states[mutual.edges[0].to].id, "A");
    assert!(draw(&mutual, &DiagramStyle::neutral(false), None).is_some());
}

#[test]
fn state_descriptions_respect_member_cap_and_entity_semicolons() {
    let s = state(
        "stateDiagram-v2\n  Busy : read &amp; write #59; sync\n  Busy : &lt;ok&gt; #quot;yes#quot; &apos;go&apos; #35;1",
    );
    let busy = s.states.iter().find(|st| st.id == "Busy").unwrap();
    assert_eq!(busy.desc, vec!["read & write ; sync", "<ok> \"yes\" 'go' #1"]);

    let mut src = String::from("stateDiagram-v2\n  A :   \n");
    for i in 0..8 {
        src.push_str(&format!("  A : d{i}\n"));
    }
    let parsed = crate::try_parse_with(&src, 2).expect("exact member cap fits");
    match parsed.diagram {
        crate::Diagram::State(st) => assert_eq!(st.states[0].desc.len(), 8),
        _ => panic!("expected state diagram"),
    }

    src.push_str("  A : d8\n");
    let err = match crate::try_parse_with(&src, 2) {
        Err(e) => e,
        Ok(_) => panic!("expected member limit error"),
    };
    assert_eq!(
        err,
        crate::MermaidError::ItemLimitExceeded {
            diagram: "stateDiagram-v2".into(),
            limit: 8,
            kind: "members",
        }
    );
}

#[test]
fn lr_composite_state_contains_self_loops_below_title_band() {
    let s = state(
        "stateDiagram-v2\n  direction LR\n  state \"Working\" as W {\n    \
         Idle --> Busy\n    Busy --> Done\n    \
         Idle --> Idle : wait\n    Busy --> Busy : poll\n    \
         Busy --> Busy : retry\n    Done --> Done : hold\n  }",
    );
    let paint = DiagramStyle { max_width: 4000.0, ..DiagramStyle::neutral(true) };
    let scene = draw(&s, &paint, None).expect("draws");
    assert!(!scene.turned);
    let p_rect = |p: &crate::canvas::model::Piece| [p.at[0], p.at[1], p.at[0] + p.size[0], p.at[1] + p.size[1]];
    let frame = p_rect(
        scene
            .pieces
            .iter()
            .find(|p| p.kind == Some(crate::canvas::model::Kind::Frame))
            .expect("composite frame"),
    );
    let title = scene.labels.iter().find(|l| l.text == "Working").expect("composite title");
    let title_bottom = title.at[1] + title.size[1];

    let mut loop_pieces = 0usize;
    for p in &scene.pieces {
        let Some(rest) = p.key.strip_prefix("e:") else { continue };
        let Some((a, b)) = rest.split_once('>') else { continue };
        let is_self = b == a || b.strip_prefix(a).is_some_and(|s| s.starts_with('~'));
        if !is_self {
            continue;
        }
        loop_pieces += 1;
        assert!(p.far.is_none(), "self-loop {} must not set far", p.key);
        let fills: Vec<usize> = p
            .shape
            .ops
            .iter()
            .filter_map(|op| match op {
                rune::shape::Op::Fill { points, .. } => Some(points.len()),
                _ => None,
            })
            .collect();
        assert_eq!(fills, [3], "self-loop {} must not emit a label-chip fill: {fills:?}", p.key);
        let r = p_rect(p);
        assert!(
            r[0] > frame[0] + 1.0 && r[2] < frame[2] - 1.0 && r[1] > frame[1] + 1.0 && r[3] < frame[3] - 1.0,
            "self-loop {} {r:?} escapes composite frame {frame:?}",
            p.key
        );
        assert!(r[1] > title_bottom, "self-loop {} {r:?} enters title band (bottom {title_bottom})", p.key);
    }
    assert_eq!(loop_pieces, 4);

    for text in ["wait", "poll", "retry", "hold"] {
        let l = scene.labels.iter().find(|l| l.text == text).unwrap_or_else(|| panic!("missing {text}"));
        let r = [l.at[0], l.at[1], l.at[0] + l.size[0], l.at[1] + l.size[1]];
        assert!(
            r[0] > frame[0] + 1.0 && r[2] < frame[2] - 1.0 && r[1] > frame[1] + 1.0 && r[3] < frame[3] - 1.0,
            "self-loop label {text:?} {r:?} escapes composite frame {frame:?}"
        );
        assert!(r[1] > title_bottom, "self-loop label {text:?} {r:?} enters title band (bottom {title_bottom})");
    }
}
