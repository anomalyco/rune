//! Long-text AT-SPI2 tests over shared [`crate::long_text`]: 64 KiB USV-checkpoint round-trips,
//! selection direction preservation, short <-> long threshold transitions, password redaction,
//! and spelling attribute runs across drawn visual lines.

use std::sync::{Arc, Mutex};

use crate::geometry::Rect;
use crate::long_text::{LINE_CLASS, LINES_BOX_CLASS};
use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{
    Action, ActionData, ActionHandler, ActionRequest, Role, TextPosition, TextSelection,
};

use super::adapter::{EventSink, TestSignal, TreeAdapter, next_adapter_id};
use super::context::{ActionHandlerMutex, AppContext};
use super::node::PlatformNode;
use super::wire::{AtspiRect, CoordType, Error, Event, Granularity, ObjectEvent, WindowBounds};

const CHECKPOINT_STRIDE: usize = 65_536;

#[derive(Debug, PartialEq, Eq)]
enum TextEv {
    SelectionChanged,
    CaretMoved(i32),
    Inserted(i32, i32, String),
    Removed(i32, i32, String),
}

struct CaptureActions {
    actions: Arc<Mutex<Vec<ActionRequest>>>,
}

impl ActionHandler for CaptureActions {
    fn do_action(&mut self, request: ActionRequest) {
        self.actions.lock().unwrap().push(request);
    }
}

fn text_events(log: &Arc<Mutex<Vec<TestSignal>>>) -> Vec<TextEv> {
    log.lock()
        .unwrap()
        .iter()
        .filter_map(|sig| match sig {
            TestSignal::Event(Event::Object { event, .. }) => match event {
                ObjectEvent::TextSelectionChanged => Some(TextEv::SelectionChanged),
                ObjectEvent::CaretMoved(offset) => Some(TextEv::CaretMoved(*offset)),
                ObjectEvent::TextInserted {
                    start_index,
                    length,
                    content,
                } => Some(TextEv::Inserted(*start_index, *length, content.clone())),
                ObjectEvent::TextRemoved {
                    start_index,
                    length,
                    content,
                } => Some(TextEv::Removed(*start_index, *length, content.clone())),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

fn make_long_field(
    value: &str,
    anchor: usize,
    focus: usize,
    key: u64,
    drawn: &[(usize, usize, Rect)],
) -> Vec<(NodeId, Node)> {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);

    let mut field = Node::new(Role::MultilineTextInput);
    field.set_value(value);
    field.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(1), character_index: anchor },
        focus: TextPosition { node: NodeId(1), character_index: focus },
    });
    field.set_children(vec![NodeId(2)]);

    let mut lbox = Node::new(Role::GenericContainer);
    lbox.set_class_name(LINES_BOX_CLASS);
    lbox.set_author_id(format!("{key:x}:0"));
    let mut child_ids = Vec::with_capacity(drawn.len());
    let mut nodes = vec![(NodeId(0), root), (NodeId(1), field)];
    let mut line_nodes = Vec::with_capacity(drawn.len());
    for (idx, &(start, end, bounds)) in drawn.iter().enumerate() {
        let lid = NodeId(100 + idx as u64);
        child_ids.push(lid);
        let mut ln = Node::new(Role::GenericContainer);
        ln.set_class_name(LINE_CLASS);
        ln.set_author_id(format!("{start}:{end}"));
        ln.set_bounds(bounds);
        let slice = &value[start..end];
        let lengths: Vec<u8> = slice.chars().map(|c| c.len_utf8() as u8).collect();
        let count = lengths.len().max(1) as f32;
        let cw = bounds.width() as f32 / count;
        let positions: Vec<f32> = (0..lengths.len()).map(|k| k as f32 * cw).collect();
        let widths: Vec<f32> = vec![cw; lengths.len()];
        ln.set_character_lengths(lengths);
        ln.set_character_positions(positions);
        ln.set_character_widths(widths);
        line_nodes.push((lid, ln));
    }
    lbox.set_children(child_ids);
    nodes.push((NodeId(2), lbox));
    nodes.extend(line_nodes);
    nodes
}

fn make_short_field(value: &str, anchor_char: usize, focus_char: usize) -> Vec<(NodeId, Node)> {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);

    let mut field = Node::new(Role::MultilineTextInput);
    field.set_value(value);
    field.set_children(vec![NodeId(10)]);
    field.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(10), character_index: anchor_char },
        focus: TextPosition { node: NodeId(10), character_index: focus_char },
    });

    let mut run = Node::new(Role::TextRun);
    run.set_value(value);
    let lengths: Vec<u8> = value.chars().map(|c| c.len_utf8() as u8).collect();
    let positions: Vec<f32> = (0..lengths.len()).map(|k| k as f32 * 8.0).collect();
    let widths: Vec<f32> = vec![8.0; lengths.len()];
    run.set_bounds(Rect::new(0.0, 0.0, lengths.len() as f64 * 8.0, 16.0));
    run.set_character_lengths(lengths);
    run.set_character_positions(positions);
    run.set_character_widths(widths);
    run.set_word_starts(vec![0]);

    vec![(NodeId(0), root), (NodeId(1), field), (NodeId(10), run)]
}

fn build(
    nodes: Vec<(NodeId, Node)>,
    focus: NodeId,
) -> (
    TreeAdapter,
    PlatformNode,
    Arc<Mutex<Vec<TestSignal>>>,
    Arc<Mutex<Vec<ActionRequest>>>,
) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let actions = Arc::new(Mutex::new(Vec::new()));
    let app_context = AppContext::new(None);
    let adapter = TreeAdapter::new(
        next_adapter_id(),
        &app_context,
        EventSink::Test(Arc::clone(&log)),
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus,
            kind: UpdateKind::Full,
        },
        true,
        WindowBounds::default(),
        Arc::new(ActionHandlerMutex::new(CaptureActions {
            actions: Arc::clone(&actions),
        })),
    );
    let field_id = adapter
        .platform_node(adapter.root_id())
        .child_at_index(0)
        .unwrap()
        .unwrap();
    let field = adapter.platform_node(field_id);
    (adapter, field, log, actions)
}

#[test]
fn long_field_selection_direction_and_non_ascii_usv_offsets() {
    let unit = "héllo 🦀 中文\n";
    let prefix = unit.repeat(4_500);
    assert!(prefix.len() > CHECKPOINT_STRIDE);
    let target = "café 🦀 world";
    let full = format!("{prefix}{target}");
    let prefix_usv = prefix.chars().count() as i32;

    let sel_a = prefix.len() + "caf".len();
    let sel_b = sel_a + "é 🦀".len();
    let drawn_rect = Rect::new(10.0, 20.0, 130.0, 40.0);
    let (mut adapter, field, log, actions) = build(
        make_long_field(&full, sel_a, sel_b, 0x1234, &[(prefix.len(), full.len(), drawn_rect)]),
        NodeId(1),
    );

    assert!(field.supports_text().unwrap());
    assert!(field.supports_editable_text().unwrap());
    assert_eq!(field.character_count().unwrap(), full.chars().count() as i32);
    assert_eq!(field.n_selections().unwrap(), 1);
    assert_eq!(field.selection(0).unwrap(), (prefix_usv + 3, prefix_usv + 6));
    assert_eq!(field.caret_offset().unwrap(), prefix_usv + 6);
    assert_eq!(field.text(prefix_usv + 3, prefix_usv + 6).unwrap(), "é 🦀");
    assert_eq!(field.text(prefix_usv + 6, -1).unwrap(), " world");
    assert!(matches!(field.text(-1, 2), Err(Error::IndexOutOfRange)));
    assert!(matches!(
        field.string_at_offset(0, Granularity::Sentence),
        Err(Error::UnsupportedTextGranularity)
    ));

    let ext = field
        .character_extents(prefix_usv + 3, CoordType::Window)
        .unwrap();
    assert_ne!(ext, AtspiRect::INVALID);
    assert_eq!(
        field.character_extents(0, CoordType::Window).unwrap(),
        AtspiRect::INVALID
    );

    // Flip direction to backward selection (anchor > focus).
    log.lock().unwrap().clear();
    adapter.update(TreeUpdate {
        nodes: make_long_field(
            &full,
            sel_b,
            sel_a,
            0x1234,
            &[(prefix.len(), full.len(), drawn_rect)],
        ),
        tree: None,
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Incremental,
    });
    assert_eq!(field.n_selections().unwrap(), 1);
    assert_eq!(field.selection(0).unwrap(), (prefix_usv + 3, prefix_usv + 6));
    assert_eq!(field.caret_offset().unwrap(), prefix_usv + 3);
    assert_eq!(
        text_events(&log),
        vec![TextEv::SelectionChanged, TextEv::CaretMoved(prefix_usv + 3)]
    );

    // SetSelection / SetCaretOffset / RemoveSelection translate USV offsets back to UTF-8 bytes.
    assert!(field.set_selection(0, prefix_usv + 3, prefix_usv + 6).unwrap());
    assert!(field.set_caret_offset(prefix_usv + 5).unwrap());
    assert!(field.remove_selection(0).unwrap());
    let recorded = actions.lock().unwrap();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[0].action, Action::SetTextSelection);
    assert_eq!(
        recorded[0].data,
        Some(ActionData::SetTextSelection(TextSelection {
            anchor: TextPosition { node: NodeId(1), character_index: sel_a },
            focus: TextPosition { node: NodeId(1), character_index: sel_b },
        }))
    );
    assert_eq!(
        recorded[1].data,
        Some(ActionData::SetTextSelection(TextSelection {
            anchor: TextPosition { node: NodeId(1), character_index: sel_a + "é ".len() },
            focus: TextPosition { node: NodeId(1), character_index: sel_a + "é ".len() },
        }))
    );
    assert_eq!(
        recorded[2].data,
        Some(ActionData::SetTextSelection(TextSelection {
            anchor: TextPosition { node: NodeId(1), character_index: sel_a },
            focus: TextPosition { node: NodeId(1), character_index: sel_a },
        }))
    );
}

#[test]
fn short_to_long_and_long_to_short_transitions_never_panic() {
    let short = "héllo 🦀";
    let (mut adapter, field, log, _) = build(make_short_field(short, 7, 1), NodeId(1));
    assert_eq!(field.selection(0).unwrap(), (1, 7));
    assert_eq!(field.caret_offset().unwrap(), 1);

    // Transition short (TextRun) -> long (field-level bytes), keeping identical backward selection.
    log.lock().unwrap().clear();
    let long = format!("{short}!");
    adapter.update(TreeUpdate {
        nodes: make_long_field(&long, short.len(), 1, 0x5678, &[]),
        tree: None,
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Incremental,
    });
    assert_eq!(field.selection(0).unwrap(), (1, 7));
    assert_eq!(field.caret_offset().unwrap(), 1);
    assert_eq!(text_events(&log), vec![TextEv::Inserted(7, 1, "!".to_string())]);

    // Transition long (field-level bytes) -> short (TextRun) collapsing selection to caret 2.
    log.lock().unwrap().clear();
    adapter.update(TreeUpdate {
        nodes: make_short_field(short, 2, 2),
        tree: None,
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Incremental,
    });
    assert_eq!(field.n_selections().unwrap(), 0);
    assert_eq!(field.selection(0).unwrap(), (-1, -1));
    assert_eq!(field.caret_offset().unwrap(), 2);
    assert_eq!(
        text_events(&log),
        vec![
            TextEv::Removed(7, 1, "!".to_string()),
            TextEv::SelectionChanged,
            TextEv::CaretMoved(2),
        ]
    );
}

#[test]
fn password_input_is_never_exposed_as_long_text() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);
    let mut pw = Node::new(Role::PasswordInput);
    pw.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(1), character_index: 0 },
        focus: TextPosition { node: NodeId(1), character_index: 4 },
    });
    let (_adapter, field, _, _) = build(vec![(NodeId(0), root), (NodeId(1), pw)], NodeId(1));
    assert!(!field.supports_text().unwrap());
    assert!(!field.supports_editable_text().unwrap());
    assert!(matches!(field.selection(0), Err(Error::UnsupportedInterface)));
}

#[test]
fn long_and_elided_fields_report_spelling_attribute_runs_and_visual_lines() {
    let make_field_with_segs =
        |value: &str, key: u64, segs: &[(usize, usize, Rect, bool, bool, bool)]| {
            let mut root = Node::new(Role::Window);
            root.set_children(vec![NodeId(1)]);

            let mut field = Node::new(Role::MultilineTextInput);
            field.set_value(value);
            field.set_text_selection(TextSelection {
                anchor: TextPosition { node: NodeId(1), character_index: 0 },
                focus: TextPosition { node: NodeId(1), character_index: 0 },
            });
            field.set_children(vec![NodeId(2)]);

            let mut lbox = Node::new(Role::GenericContainer);
            lbox.set_class_name(LINES_BOX_CLASS);
            lbox.set_author_id(format!("{key:x}:0"));
            let mut child_ids = Vec::with_capacity(segs.len());
            let mut nodes = vec![(NodeId(0), root), (NodeId(1), field)];
            let mut line_nodes = Vec::with_capacity(segs.len());
            for (idx, &(start, end, bounds, is_err, has_prev, has_next)) in segs.iter().enumerate()
            {
                let lid = NodeId(100 + idx as u64);
                child_ids.push(lid);
                let mut ln = Node::new(Role::GenericContainer);
                ln.set_class_name(LINE_CLASS);
                ln.set_author_id(format!("{start}:{end}"));
                ln.set_bounds(bounds);
                if is_err {
                    ln.set_is_spelling_error();
                }
                if has_prev {
                    ln.set_previous_on_line(NodeId(100 + idx as u64 - 1));
                }
                if has_next {
                    ln.set_next_on_line(NodeId(100 + idx as u64 + 1));
                }
                let slice = &value[start..end];
                let lengths: Vec<u8> = slice.chars().map(|c| c.len_utf8() as u8).collect();
                let count = lengths.len().max(1) as f32;
                let cw = bounds.width() as f32 / count;
                let positions: Vec<f32> = (0..lengths.len()).map(|k| k as f32 * cw).collect();
                let widths: Vec<f32> = vec![cw; lengths.len()];
                ln.set_character_lengths(lengths);
                ln.set_character_positions(positions);
                ln.set_character_widths(widths);
                line_nodes.push((lid, ln));
            }
            lbox.set_children(child_ids);
            nodes.push((NodeId(2), lbox));
            nodes.extend(line_nodes);
            nodes
        };

    // 1. Long multi-byte field > 64 KiB with a visual line split around misspelled "wrnog".
    let prefix = "héllo 🦀\n".repeat(5_500);
    assert!(prefix.len() > CHECKPOINT_STRIDE);
    let prefix_usv = prefix.chars().count() as i32;
    let line0 = "Hello wrnog world\n";
    let line1 = "next line";
    let full = format!("{prefix}{line0}{line1}");
    let total_usv = full.chars().count() as i32;
    let b0 = prefix.len();
    let b1 = b0 + "Hello ".len();
    let b2 = b1 + "wrnog".len();
    let b3 = b0 + line0.len();
    let b4 = full.len();

    let (_adapter, field, _, _) = build(
        make_field_with_segs(
            &full,
            0x2468,
            &[
                (b0, b1, Rect::new(0.0, 0.0, 48.0, 20.0), false, false, true),
                (b1, b2, Rect::new(48.0, 0.0, 88.0, 20.0), true, true, true),
                (b2, b3, Rect::new(88.0, 0.0, 140.0, 20.0), false, true, false),
                (b3, b4, Rect::new(0.0, 20.0, 72.0, 40.0), false, false, false),
            ],
        ),
        NodeId(1),
    );

    let (attrs0, s0, e0) = field.text_attribute_run(prefix_usv, false).unwrap();
    assert!(!attrs0.contains_key("invalid"));
    assert_eq!((s0, e0), (0, prefix_usv + 6));

    let (attrs1, s1, e1) = field.text_attribute_run(prefix_usv + 6, false).unwrap();
    assert_eq!(attrs1.get("invalid").map(String::as_str), Some("spelling"));
    assert_eq!((s1, e1), (prefix_usv + 6, prefix_usv + 11));

    let (attrs1_def, s1d, e1d) = field.text_attribute_run(prefix_usv + 10, true).unwrap();
    assert_eq!(attrs1_def.get("invalid").map(String::as_str), Some("spelling"));
    assert_eq!((s1d, e1d), (prefix_usv + 6, prefix_usv + 11));

    let (attrs2, s2, e2) = field.text_attribute_run(prefix_usv + 11, false).unwrap();
    assert!(!attrs2.contains_key("invalid"));
    assert_eq!((s2, e2), (prefix_usv + 11, total_usv));

    assert_eq!(field.text_attribute_value(prefix_usv, "invalid").unwrap(), "");
    assert_eq!(field.text_attribute_value(prefix_usv + 6, "invalid").unwrap(), "spelling");
    assert_eq!(field.text_attribute_value(prefix_usv + 10, "invalid").unwrap(), "spelling");
    assert_eq!(field.text_attribute_value(prefix_usv + 11, "invalid").unwrap(), "");

    // Visual-line granularity stays unified across spelling-split segments.
    assert_eq!(
        field.string_at_offset(prefix_usv, Granularity::Line).unwrap(),
        (line0.to_string(), prefix_usv, prefix_usv + line0.len() as i32)
    );
    assert_eq!(
        field.string_at_offset(prefix_usv + 7, Granularity::Line).unwrap(),
        (line0.to_string(), prefix_usv, prefix_usv + line0.len() as i32)
    );

    // 2. Elided field: visible "wrnog" is marked; hidden "anotherr" past ellipsis stays clean.
    let elided_val = "wrnog visible extra filler before anotherr hidden";
    let (_eadapter, efield, _, _) = build(
        make_field_with_segs(
            elided_val,
            0x9abc,
            &[
                (0, 5, Rect::new(0.0, 0.0, 40.0, 20.0), true, false, true),
                (5, elided_val.len(), Rect::new(40.0, 0.0, 140.0, 20.0), false, true, false),
            ],
        ),
        NodeId(1),
    );
    let (ea0, es0, ee0) = efield.text_attribute_run(0, false).unwrap();
    assert_eq!(ea0.get("invalid").map(String::as_str), Some("spelling"));
    assert_eq!((es0, ee0), (0, 5));

    let (ea1, es1, ee1) = efield.text_attribute_run(34, false).unwrap();
    assert!(!ea1.contains_key("invalid"));
    assert_eq!((es1, ee1), (5, elided_val.len() as i32));

    // 3. Misspelled word at document end reports invalid:spelling at end offset.
    let tail_val = "ok wrnog";
    let (_tadapter, tfield, _, _) = build(
        make_field_with_segs(
            tail_val,
            0xdef0,
            &[
                (0, 3, Rect::new(0.0, 0.0, 24.0, 20.0), false, false, true),
                (3, 8, Rect::new(24.0, 0.0, 64.0, 20.0), true, true, false),
            ],
        ),
        NodeId(1),
    );
    let (ta, ts, te) = tfield.text_attribute_run(8, false).unwrap();
    assert_eq!(ta.get("invalid").map(String::as_str), Some("spelling"));
    assert_eq!((ts, te), (3, 8));
    assert_eq!(tfield.text_attribute_value(8, "invalid").unwrap(), "spelling");
    assert_eq!(tfield.text_attribute_value(0, "invalid").unwrap(), "");
}

#[test]
fn set_selection_preserves_backward_direction_on_short_and_long_fields() {
    let sample = "0123456789ab";

    // 1. Short field (`TextRun`): SetSelection(0, 8, 3) -> anchor=8, focus=3.
    let (_short_adapter, short_field, _, short_actions) =
        build(make_short_field(sample, 0, 0), NodeId(1));
    assert!(short_field.set_selection(0, 8, 3).unwrap());
    let recorded_short = short_actions.lock().unwrap();
    assert_eq!(
        recorded_short.as_slice(),
        &[ActionRequest {
            action: Action::SetTextSelection,
            target_tree: TreeId::ROOT,
            target_node: NodeId(1),
            data: Some(ActionData::SetTextSelection(TextSelection {
                anchor: TextPosition { node: NodeId(10), character_index: 8 },
                focus: TextPosition { node: NodeId(10), character_index: 3 },
            })),
        }]
    );

    // 2. Long field (`long_text`): SetSelection(0, 8, 3) -> anchor=8, focus=3 (byte offsets).
    let (_long_adapter, long_field, _, long_actions) =
        build(make_long_field(sample, 0, 0, 0x3333, &[]), NodeId(1));
    assert!(long_field.set_selection(0, 8, 3).unwrap());
    let recorded_long = long_actions.lock().unwrap();
    assert_eq!(
        recorded_long.as_slice(),
        &[ActionRequest {
            action: Action::SetTextSelection,
            target_tree: TreeId::ROOT,
            target_node: NodeId(1),
            data: Some(ActionData::SetTextSelection(TextSelection {
                anchor: TextPosition { node: NodeId(1), character_index: 8 },
                focus: TextPosition { node: NodeId(1), character_index: 3 },
            })),
        }]
    );
}