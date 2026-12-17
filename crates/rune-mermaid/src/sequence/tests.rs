use super::*;
use crate::DiagramStyle;

fn seq(src: &str) -> Sequence {
    match crate::parse(src).map(|p| p.diagram) {
        Some(crate::Diagram::Sequence(s)) => s,
        _ => panic!("not a sequence diagram: {src:?}"),
    }
}

#[test]
fn participants_messages_and_activation() {
    let s = seq(
        "sequenceDiagram\n  autonumber\n  actor U as User\n  participant A as API server\n  U->>+A: GET /items\n  A-->>-U: 200 OK\n  A->B: plain\n  B-->A: dotted\n  A-xB: lost\n  B--)A: async\n  A<<->>B: both\n  A->>A: think",
    );
    assert!(s.autonumber);
    let names: Vec<(&str, &str, Kind)> = s.participants.iter().map(|p| (p.id.as_str(), p.label.as_str(), p.kind)).collect();
    assert_eq!(names, [("U", "User", Kind::Actor), ("A", "API server", Kind::Box), ("B", "B", Kind::Box)]);
    let msgs: Vec<&Message> = s.events.iter().filter_map(|e| if let Event::Message(m) = e { Some(m) } else { None }).collect();
    assert_eq!((msgs[0].from, msgs[0].to, msgs[0].text.as_str(), msgs[0].activate), (0, 1, "GET /items", true));
    assert_eq!((msgs[1].dotted, msgs[1].tip, msgs[1].deactivate), (true, Tip::Filled, true));
    assert_eq!((msgs[2].dotted, msgs[2].tip), (false, Tip::None));
    assert_eq!((msgs[3].dotted, msgs[3].tip), (true, Tip::None));
    assert_eq!(msgs[4].tip, Tip::Cross);
    assert_eq!((msgs[5].dotted, msgs[5].tip), (true, Tip::Open));
    assert!(msgs[6].both);
    assert_eq!((msgs[7].from, msgs[7].to), (1, 1));
}

#[test]
fn notes_frames_boxes_and_explicit_activation() {
    let s = seq(
        "sequenceDiagram\n\
         title Frame commit\n\
         box rgb(30, 60, 90) Desk\n\
           participant web-app\n\
         end\n\
         box Storage\n\
           participant db\n\
         end\n\
         Note right of web-app: thinks\n\
         note over web-app,db: shared<br>two lines\n\
         loop Every minute\n\
           web-app->>db: ping\n\
         end\n\
         alt ok\n\
           activate db\n\
           db-->>web-app: rows\n\
           deactivate db\n\
         else error\n\
           db-->>web-app: 500\n\
         end\n\
         rect rgb(40, 80, 60)\n\
           opt maybe\n\
             web-app->db: x\n\
           end\n\
         end",
    );
    assert_eq!(s.title.as_deref(), Some("Frame commit"));
    assert_eq!(s.boxes.len(), 2);
    assert_eq!(s.boxes[0].title, "Desk");
    assert!(s.boxes[0].color.is_some());
    assert_eq!(s.participants[0].group, Some(0));
    assert_eq!(s.participants[1].group, Some(1));
    assert_eq!(s.participants[0].id, "web-app", "dashes in names");
    assert!(matches!(s.events[0], Event::Note(NotePos::Right(0), ref t) if t == "thinks"));
    assert!(matches!(s.events[1], Event::Note(NotePos::Over(0, 1), ref t) if t == "shared\ntwo lines"));
    assert!(matches!(s.events[2], Event::Open { kind: Some(ref k), ref label, .. } if k == "loop" && label == "Every minute"));
    assert!(s.events.iter().any(|e| matches!(e, Event::Else(l) if l == "error")));
    assert!(s.events.iter().any(|e| matches!(e, Event::Activate(1))));
    assert!(s.events.iter().any(|e| matches!(e, Event::Open { kind: None, fill: Some(_), .. })));
    assert_eq!(s.events.iter().filter(|e| matches!(e, Event::End)).count(), 4);
    assert!(draw(&s, &DiagramStyle::neutral(true)).is_some());
}

#[test]
fn only_sources_where_nothing_reads_are_rejected() {
    for src in ["sequenceDiagram", "sequenceDiagram\nA something B", "sequenceDiagram\n->>B: no sender\nend\nelse x"] {
        assert!(crate::parse(src).is_none(), "{src:?}");
    }
}

#[test]
fn a_line_that_does_not_read_is_skipped() {
    let msgs = |src: &str| seq(src).events.iter().filter(|e| matches!(e, Event::Message(_))).count();
    for src in [
        "sequenceDiagram\nA something B\nA->>B: hi",
        "sequenceDiagram\n->>B: no sender\nA->>B: hi",
        "sequenceDiagram\nA->>: no receiver\nA->>B: hi",
        "sequenceDiagram\nend\nelse x\nA->>B: hi",
        "sequenceDiagram\nNote sideways of A: x\nNote over A no colon\nA->>B: hi",
    ] {
        assert_eq!(msgs(src), 1, "{src:?}");
        assert_eq!(seq(src).participants.len(), 2, "a line that fails adds no participants: {src:?}");
    }
    let s = seq("sequenceDiagram\nloop unclosed\n  A->>B: hi\nbox unclosed\n  participant C");
    assert!(matches!(s.events.last(), Some(Event::End)), "an open frame closes at the end");
    assert_eq!(s.participants[2].group, Some(0));
    let s = seq("sequenceDiagram\nparticipant A@{ \"type\": \"database\" }\nA->>B: hi");
    assert_eq!(s.participants[0].label, "A");
}

#[test]
fn participant_types_draw_their_own_heads() {
    let src = "sequenceDiagram\n  participant W@{ \"type\": \"boundary\" }\n  participant C@{ \"type\" : \"control\" }\n  participant E@{ \"type\": \"entity\" }\n  participant D@{ \"type\": \"database\" }\n  participant L@{ \"type\": \"collections\" }\n  participant Q@{ \"type\": \"queue\" }\n  participant P@{ \"type\": \"mystery\" }\n  W->>C: a\n  C->>E: b\n  E->>D: c\n  D->>L: d\n  L->>Q: e\n  Q->>P: f";
    let s = seq(src);
    let kinds: Vec<Kind> = s.participants.iter().map(|p| p.kind).collect();
    assert_eq!(kinds, [Kind::Boundary, Kind::Control, Kind::Entity, Kind::Database, Kind::Collections, Kind::Queue, Kind::Box]);
    assert!(draw(&s, &DiagramStyle::neutral(false)).is_some());
}

#[test]
fn create_destroy_and_numbering() {
    let s = seq(
        "sequenceDiagram\n  autonumber 10 5\n  A->>B: hello\n  create participant C\n  B->>C: make\n  destroy C\n  C-->>B: bye\n  autonumber off\n  A->>B: quiet",
    );
    let has = |f: &dyn Fn(&Event) -> bool| s.events.iter().any(f);
    assert!(has(&|e| matches!(e, Event::Number(Some((10, 5))))));
    assert!(has(&|e| matches!(e, Event::Number(None))));
    assert!(has(&|e| matches!(e, Event::Create(2))));
    assert!(has(&|e| matches!(e, Event::Destroy(2))));
    let paint = DiagramStyle::neutral(false);
    let scene = draw(&s, &paint).unwrap();
    let both = crate::scene("sequenceDiagram\n  A->>B: hello\n  B->>C: make\n  C-->>B: bye\n  A->>B: quiet", &paint, None).unwrap();
    assert!(scene.size[1] > both.size[1], "the created head takes room of its own");
    assert!(crate::parse("sequenceDiagram\n  autonumber many\n  A->>B: hi").is_some(), "an autonumber it can't read is skipped");
}

#[test]
fn nesting_past_the_bound_still_rejects() {
    let deep = "loop x\n".repeat(crate::MAX_DEPTH + 1);
    assert!(crate::parse(&format!("sequenceDiagram\n{deep}A->>B: hi")).is_none());
}

#[test]
fn every_prefix_draws_or_falls_back_without_panicking() {
    crate::tests::assert_prefixes_never_panic(
        "sequenceDiagram\n  autonumber\n  actor U as User\n  U->>+A: hi\n  loop retry\n    A->>B: call\n    B--xA: fail\n  end\n  Note left of U: waits\n  A-->>-U: done",
        true,
    );
}

#[test]
fn long_messages_widen_their_gap() {
    let paint = DiagramStyle::neutral(false);
    let narrow = crate::scene("sequenceDiagram\nA->>B: hi", &paint, None).unwrap();
    let wide = crate::scene("sequenceDiagram\nA->>B: a much longer message that needs room", &paint, None).unwrap();
    assert!(wide.size[0] > narrow.size[0] + 100.0, "{:?} vs {:?}", wide.size, narrow.size);
}

#[test]
fn self_messages_advance_autonumber_and_duplicate_create_or_many_boxes_stay_safe() {
    let paint = DiagramStyle::neutral(false);
    let head_x = |scene: &crate::canvas::Scene, key: &str| {
        scene.pieces.iter().find(|p| p.key == key).expect(key).at[0]
    };

    let numbered = crate::scene(
        "sequenceDiagram\n  autonumber\n  A->>B: first\n  B->>B: self\n  B->>A: last",
        &paint,
        None,
    )
    .expect("draws");
    let texts: Vec<&str> = numbered.labels.iter().map(|l| l.text.as_str()).collect();
    assert!(texts.contains(&"1") && texts.contains(&"2") && texts.contains(&"3"), "labels={texts:?}");

    let plain_self = crate::scene(
        "sequenceDiagram\n  participant A\n  participant B\n  A->>A: check local session cache hit now",
        &paint,
        None,
    )
    .expect("draws");
    let auto_self = crate::scene(
        "sequenceDiagram\n  autonumber\n  participant A\n  participant B\n  A->>A: check local session cache hit now",
        &paint,
        None,
    )
    .expect("draws");
    let gap_plain = head_x(&plain_self, "n:p1") - head_x(&plain_self, "n:p0");
    let gap_auto = head_x(&auto_self, "n:p1") - head_x(&auto_self, "n:p0");
    assert!(gap_auto > gap_plain + 15.0, "{gap_auto} vs {gap_plain}");

    let dup = seq(
        "sequenceDiagram\n  create participant A\n  create participant A\n  A->>B: hi\n  create actor B",
    );
    let creates: Vec<usize> = dup
        .events
        .iter()
        .filter_map(|e| if let Event::Create(i) = *e { Some(i) } else { None })
        .collect();
    assert_eq!(creates, vec![0], "only the first declaration emits Event::Create");
    assert!(draw(&dup, &paint).is_some());

    let nested = seq("sequenceDiagram\n  box Outer\n  box Inner\n  participant A\n  end\n  A->>B: hi");
    assert_eq!(nested.boxes.len(), 1);
    assert_eq!(nested.participants[0].group, Some(0));
    assert_eq!(nested.participants[1].group, None);

    let many_boxes = format!("sequenceDiagram\n{}  A->>B: hi\n", "  box\n  end\n".repeat(4));
    assert!(matches!(
        crate::try_parse_with(&many_boxes, 4),
        Err(crate::MermaidError::ItemLimitExceeded { limit: 4, kind: "items", .. })
    ));
    assert!(crate::try_parse_with(&many_boxes, 5).is_ok());

    let narrow_note = crate::scene("sequenceDiagram\n  A->>B: x\n  B->>C: y\n  Note over B: ok", &paint, None)
        .expect("draws");
    let wide_note = crate::scene(
        "sequenceDiagram\n  A->>B: x\n  B->>C: y\n  Note over B: a wide note with many short words in it so it sits wide",
        &paint,
        None,
    )
    .expect("draws");
    assert!(
        head_x(&wide_note, "n:p1") - head_x(&wide_note, "n:p0")
            > head_x(&narrow_note, "n:p1") - head_x(&narrow_note, "n:p0") + 20.0
    );
    assert!(
        head_x(&wide_note, "n:p2") - head_x(&wide_note, "n:p1")
            > head_x(&narrow_note, "n:p2") - head_x(&narrow_note, "n:p1") + 20.0
    );

    let narrow_span = crate::scene("sequenceDiagram\n  A->>B: x\n  Note over A, B: ok", &paint, None)
        .expect("draws");
    let wide_span = crate::scene(
        "sequenceDiagram\n  A->>B: x\n  Note over B, A: a wide note with many short words in it so it spans wide",
        &paint,
        None,
    )
    .expect("draws");
    assert!(
        head_x(&wide_span, "n:p1") - head_x(&wide_span, "n:p0")
            > head_x(&narrow_span, "n:p1") - head_x(&narrow_span, "n:p0") + 20.0
    );
}

#[test]
fn auto_closed_frames_count_toward_item_limit() {
    let src = "sequenceDiagram\n  box Group\n    participant A\n  end\n  loop unclosed\n";
    assert!(matches!(
        crate::try_parse_with(src, 2),
        Err(crate::MermaidError::ItemLimitExceeded { limit: 2, kind: "items", .. })
    ));
    assert!(crate::try_parse_with(src, 3).is_ok());
}
