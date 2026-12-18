//! Unit tests for Linux AT-SPI2 `org.a11y.atspi.Hypertext` and `org.a11y.atspi.Hyperlink`
//! advertisement, Unicode-scalar offset resolution, boundary scoping, D-Bus wire encoding,
//! and incremental interface updates.

use std::sync::{Arc, Mutex};

use rune_dbus::{DbusDecode, Decoder, EncodedBody, Interface as DbusInterface, Value, VarDict};

use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{Action, ActionHandler, ActionRequest, Role, TextPosition, TextSelection};

use super::adapter::{EventSink, TestSignal, TreeAdapter, next_adapter_id};
use super::context::{ActionHandlerMutex, AppContext};
use super::interfaces::{HyperlinkInterface, HypertextInterface};
use super::wire::{Error, Interface, InterfaceSet, ObjectAddress, ObjectId, WindowBounds};

struct NoOpActionHandler;

impl ActionHandler for NoOpActionHandler {
    fn do_action(&mut self, _request: ActionRequest) {}
}

fn build_adapter(nodes: Vec<(NodeId, Node)>) -> (TreeAdapter, Arc<Mutex<Vec<TestSignal>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let app_context = AppContext::new(None);
    let adapter = TreeAdapter::new(
        next_adapter_id(),
        &app_context,
        EventSink::Test(Arc::clone(&log)),
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        false,
        WindowBounds::default(),
        Arc::new(ActionHandlerMutex::new(NoOpActionHandler)),
    );
    (adapter, log)
}

fn incremental(nodes: Vec<(NodeId, Node)>) -> TreeUpdate {
    TreeUpdate {
        nodes,
        tree: None,
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Incremental,
    }
}

fn with_children(role: Role, children: &[NodeId]) -> Node {
    let mut node = Node::new(role);
    node.set_children(children.to_vec());
    node
}

fn make_run(text: &str) -> Node {
    let mut run = Node::new(Role::TextRun);
    run.set_value(text);
    let lengths: Vec<u8> = text.chars().map(|c| c.len_utf8() as u8).collect();
    run.set_character_lengths(lengths);
    run
}

fn make_link(url: Option<&str>, children: &[NodeId]) -> Node {
    let mut link = with_children(Role::Link, children);
    if let Some(url) = url {
        link.set_url(url);
    }
    link
}

fn call_ht_empty(iface: &HypertextInterface, member: &str) -> EncodedBody {
    let mut dec = Decoder::new(&[], false, &[]);
    iface.dispatch(member, &mut dec).expect(member)
}

fn call_ht_i32(iface: &HypertextInterface, member: &str, arg: i32) -> EncodedBody {
    let encoded = EncodedBody::encode(&(arg,)).expect("encode i32");
    let mut dec = Decoder::new(&encoded.bytes, false, &[]);
    iface.dispatch(member, &mut dec).expect(member)
}

fn call_hl_empty(iface: &HyperlinkInterface, member: &str) -> EncodedBody {
    let mut dec = Decoder::new(&[], false, &[]);
    iface.dispatch(member, &mut dec).expect(member)
}

fn call_hl_i32(iface: &HyperlinkInterface, member: &str, arg: i32) -> EncodedBody {
    let encoded = EncodedBody::encode(&(arg,)).expect("encode i32");
    let mut dec = Decoder::new(&encoded.bytes, false, &[]);
    iface.dispatch(member, &mut dec).expect(member)
}

fn decode_i32(body: &EncodedBody) -> i32 {
    assert_eq!(body.signature.as_str(), "i");
    let mut dec = Decoder::new(&body.bytes, false, &[]);
    dec.read_i32().expect("decode i32")
}

fn decode_address(body: &EncodedBody) -> ObjectAddress {
    assert_eq!(body.signature.as_str(), "(so)");
    let mut dec = Decoder::new(&body.bytes, false, &[]);
    ObjectAddress::decode(&mut dec).expect("decode ObjectAddress")
}

#[test]
fn hypertext_and_hyperlink_advertisement_and_wire_name() {
    let (adapter, _) = build_adapter(vec![
        (
            NodeId(0),
            with_children(
                Role::Window,
                &[
                    NodeId(1),
                    NodeId(2),
                    NodeId(3),
                    NodeId(4),
                    NodeId(5),
                    NodeId(6),
                ],
            ),
        ),
        (NodeId(1), with_children(Role::Document, &[NodeId(10)])),
        (NodeId(10), make_link(Some("https://example.com"), &[])),
        (NodeId(2), Node::new(Role::Document)),
        (
            NodeId(3),
            with_children(Role::Label, &[NodeId(11), NodeId(12)]),
        ),
        (NodeId(11), make_run("See ")),
        (NodeId(12), make_link(None, &[NodeId(13)])),
        (NodeId(13), make_run("here")),
        (NodeId(4), with_children(Role::Label, &[NodeId(14)])),
        (NodeId(14), make_run("plain")),
        // Label without TextRuns does not expose Text, so it does not expose Hypertext.
        (NodeId(5), with_children(Role::Label, &[NodeId(15)])),
        (NodeId(15), make_link(Some("https://rune.dev"), &[])),
        (NodeId(6), Node::new(Role::Button)),
    ]);

    for id in [NodeId(1), NodeId(3)] {
        let ifaces = adapter.platform_node(id).interfaces().unwrap();
        assert!(ifaces.contains(Interface::Text));
        assert!(ifaces.contains(Interface::Hypertext));
    }
    for id in [NodeId(2), NodeId(4), NodeId(5), NodeId(6)] {
        let pn = adapter.platform_node(id);
        assert!(!pn.interfaces().unwrap().contains(Interface::Hypertext));
        assert_eq!(pn.hypertext_n_links(), Err(Error::UnsupportedInterface));
        assert_eq!(pn.hypertext_link(0), Err(Error::UnsupportedInterface));
        assert_eq!(pn.hypertext_link_index(0), Err(Error::UnsupportedInterface));
    }
    for id in [NodeId(10), NodeId(12), NodeId(15)] {
        assert!(
            adapter
                .platform_node(id)
                .interfaces()
                .unwrap()
                .contains(Interface::Hyperlink)
        );
    }
    let btn = adapter.platform_node(NodeId(6));
    assert!(!btn.interfaces().unwrap().contains(Interface::Hyperlink));
    assert_eq!(btn.n_anchors(), Err(Error::UnsupportedInterface));
    assert_eq!(
        btn.hyperlink_start_index(),
        Err(Error::UnsupportedInterface)
    );
    assert_eq!(btn.hyperlink_end_index(), Err(Error::UnsupportedInterface));
    assert_eq!(btn.hyperlink_object(0), Err(Error::UnsupportedInterface));
    assert_eq!(btn.uri(0), Err(Error::UnsupportedInterface));
    assert_eq!(btn.hyperlink_is_valid(), Err(Error::UnsupportedInterface));

    assert_eq!(
        Interface::Hypertext.as_dbus_name(),
        "org.a11y.atspi.Hypertext"
    );
    let encoded = EncodedBody::encode(&(InterfaceSet::new(Interface::Hypertext),)).unwrap();
    let mut dec = Decoder::new(&encoded.bytes, false, &[]);
    assert!(dec.read_u32().unwrap() > 0);
    assert_eq!(dec.read_str().unwrap(), "org.a11y.atspi.Hypertext");
}

#[test]
fn hypertext_offsets_use_unicode_scalars_for_cyrillic_emoji_and_multi_run_links() {
    let (adapter, _) = build_adapter(vec![
        (NodeId(0), with_children(Role::Window, &[NodeId(1)])),
        (
            NodeId(1),
            with_children(Role::Label, &[NodeId(2), NodeId(3), NodeId(6), NodeId(7)]),
        ),
        // 7 Unicode scalars, 13 UTF-8 bytes.
        (NodeId(2), make_run("Привет ")),
        // Multi-run link spanning [7, 13): "мир " (4 USVs) + "🌍!" (2 USVs, 3 UTF-16 units).
        (
            NodeId(3),
            make_link(Some("https://example.com"), &[NodeId(4), NodeId(5)]),
        ),
        (NodeId(4), make_run("мир ")),
        (NodeId(5), make_run("🌍!")),
        // 3 Unicode scalars: [13, 16).
        (NodeId(6), make_run(" и ")),
        // Wrapped inside a transparent GenericContainer: [16, 19).
        (
            NodeId(7),
            with_children(Role::GenericContainer, &[NodeId(8)]),
        ),
        (NodeId(8), make_link(Some("https://rune.dev"), &[NodeId(9)])),
        (NodeId(9), make_run("код")),
    ]);

    let label = adapter.platform_node(NodeId(1));
    assert_eq!(label.character_count().unwrap(), 19);
    assert_eq!(label.hypertext_n_links().unwrap(), 2);
    assert_eq!(label.hypertext_link(0).unwrap(), Some(NodeId(3)));
    assert_eq!(label.hypertext_link(1).unwrap(), Some(NodeId(8)));

    let link0 = adapter.platform_node(NodeId(3));
    assert_eq!(link0.hyperlink_start_index().unwrap(), 7);
    assert_eq!(link0.hyperlink_end_index().unwrap(), 13);
    assert_eq!(label.text(7, 13).unwrap(), "мир 🌍!");

    let link1 = adapter.platform_node(NodeId(8));
    assert_eq!(link1.hyperlink_start_index().unwrap(), 16);
    assert_eq!(link1.hyperlink_end_index().unwrap(), 19);
    assert_eq!(label.text(16, 19).unwrap(), "код");

    for (offset, expected) in [
        (i32::MIN, -1),
        (-1, -1),
        (0, -1),
        (6, -1),
        (7, 0),
        (10, 0),
        (11, 0),
        (12, 0),
        (13, -1),
        (15, -1),
        (16, 1),
        (18, 1),
        (19, -1),
        (i32::MAX, -1),
    ] {
        assert_eq!(
            label.hypertext_link_index(offset).unwrap(),
            expected,
            "offset {offset}"
        );
    }
}

#[test]
fn hypertext_and_hyperlink_wire_dispatch_introspection_and_bounds() {
    let (adapter, _) = build_adapter(vec![
        (NodeId(0), with_children(Role::Window, &[NodeId(1)])),
        (
            NodeId(1),
            with_children(Role::Label, &[NodeId(2), NodeId(3)]),
        ),
        (NodeId(2), make_run("See ")),
        (
            NodeId(3),
            make_link(Some("https://example.com/docs"), &[NodeId(4)]),
        ),
        (NodeId(4), make_run("docs")),
    ]);

    let bus = ":1.77";
    let ht = HypertextInterface::new(bus.to_string(), adapter.platform_node(NodeId(1)));
    assert_eq!(ht.name(), "org.a11y.atspi.Hypertext");
    assert!(ht.get_property("GetNLinks").is_none());
    let mut props = VarDict::new();
    ht.get_all_properties(&mut props);
    assert!(props.is_empty());
    assert_eq!(ht.expected_method_signature("GetNLinks"), Some(""));
    assert_eq!(ht.expected_method_signature("GetLink"), Some("i"));
    assert_eq!(ht.expected_method_signature("GetLinkIndex"), Some("i"));
    assert_eq!(ht.expected_method_signature("Unknown"), None);

    let mut xml = String::new();
    ht.introspect_xml(&mut xml);
    assert!(xml.contains(r#"<method name="GetNLinks">"#));
    assert!(xml.contains(r#"<method name="GetLink">"#));
    assert!(xml.contains(r#"<method name="GetLinkIndex">"#));
    assert!(xml.contains(r#"type="(so)""#));

    assert_eq!(decode_i32(&call_ht_empty(&ht, "GetNLinks")), 1);
    let link_addr = ObjectId::Node {
        adapter: adapter.id(),
        node: NodeId(3),
    }
    .to_address(bus);
    assert_eq!(decode_address(&call_ht_i32(&ht, "GetLink", 0)), link_addr);
    for bad in [i32::MIN, -1, 1, i32::MAX] {
        assert_eq!(
            decode_address(&call_ht_i32(&ht, "GetLink", bad)),
            ObjectAddress::null()
        );
    }
    assert_eq!(decode_i32(&call_ht_i32(&ht, "GetLinkIndex", 4)), 0);
    assert_eq!(decode_i32(&call_ht_i32(&ht, "GetLinkIndex", 7)), 0);
    for bad in [i32::MIN, -1, 3, 8, i32::MAX] {
        assert_eq!(decode_i32(&call_ht_i32(&ht, "GetLinkIndex", bad)), -1);
    }
    let mut empty_dec = Decoder::new(&[], false, &[]);
    assert!(ht.dispatch("NoSuchMethod", &mut empty_dec).is_err());

    let hl = HyperlinkInterface::new(bus.to_string(), adapter.platform_node(NodeId(3)));
    assert_eq!(hl.name(), "org.a11y.atspi.Hyperlink");
    assert_eq!(hl.get_property("NAnchors").unwrap().unwrap(), Value::I16(1));
    assert_eq!(
        hl.get_property("StartIndex").unwrap().unwrap(),
        Value::I32(4)
    );
    assert_eq!(hl.get_property("EndIndex").unwrap().unwrap(), Value::I32(8));
    assert_eq!(decode_address(&call_hl_i32(&hl, "GetObject", 0)), link_addr);
    for bad in [i32::MIN, -1, 1, i32::MAX] {
        assert_eq!(
            decode_address(&call_hl_i32(&hl, "GetObject", bad)),
            ObjectAddress::null()
        );
        let uri_body = call_hl_i32(&hl, "GetURI", bad);
        assert_eq!(uri_body.signature.as_str(), "s");
        let mut dec = Decoder::new(&uri_body.bytes, false, &[]);
        assert_eq!(dec.read_str().unwrap(), "");
    }
    let uri_body = call_hl_i32(&hl, "GetURI", 0);
    assert_eq!(uri_body.signature.as_str(), "s");
    let mut uri_dec = Decoder::new(&uri_body.bytes, false, &[]);
    assert_eq!(uri_dec.read_str().unwrap(), "https://example.com/docs");
    let valid_body = call_hl_empty(&hl, "IsValid");
    assert_eq!(valid_body.signature.as_str(), "b");
    let mut valid_dec = Decoder::new(&valid_body.bytes, false, &[]);
    assert!(valid_dec.read_bool().unwrap());
}

#[test]
fn hyperlink_validity_sibling_leaf_links_and_defunct_errors() {
    let mut clickable_hrefless = make_link(None, &[]);
    clickable_hrefless.add_action(Action::Click);
    let inert_hrefless = make_link(None, &[]);
    let mut sibling_leaf = make_link(Some("https://example.com/leaf"), &[]);
    sibling_leaf.set_label("docs");

    let (adapter, _) = build_adapter(vec![
        (
            NodeId(0),
            with_children(Role::Window, &[NodeId(1), NodeId(2), NodeId(3), NodeId(4)]),
        ),
        (NodeId(1), make_link(Some("https://example.com"), &[])),
        (NodeId(2), clickable_hrefless),
        (NodeId(3), inert_hrefless),
        // Leaf sibling link without child TextRuns (matching rune-runtime-a11y emission).
        (
            NodeId(4),
            with_children(Role::Label, &[NodeId(5), NodeId(6)]),
        ),
        (NodeId(5), make_run("See docs")),
        (NodeId(6), sibling_leaf),
    ]);

    let standalone = adapter.platform_node(NodeId(1));
    assert_eq!(standalone.n_anchors().unwrap(), 1);
    assert!(standalone.hyperlink_is_valid().unwrap());
    assert_eq!(standalone.hyperlink_start_index().unwrap(), -1);
    assert_eq!(standalone.hyperlink_end_index().unwrap(), -1);

    let click_only = adapter.platform_node(NodeId(2));
    assert_eq!(click_only.n_anchors().unwrap(), 1);
    assert!(click_only.hyperlink_is_valid().unwrap());
    assert_eq!(click_only.uri(0).unwrap(), "");
    assert_eq!(click_only.hyperlink_object(0).unwrap(), Some(NodeId(2)));

    let inert = adapter.platform_node(NodeId(3));
    assert_eq!(inert.n_anchors().unwrap(), 1);
    assert!(!inert.hyperlink_is_valid().unwrap());

    let label = adapter.platform_node(NodeId(4));
    assert_eq!(label.hypertext_n_links().unwrap(), 1);
    assert_eq!(label.hypertext_link(0).unwrap(), Some(NodeId(6)));
    assert_eq!(label.hypertext_link_index(4).unwrap(), -1);
    let leaf = adapter.platform_node(NodeId(6));
    assert_eq!(leaf.hyperlink_start_index().unwrap(), -1);
    assert_eq!(leaf.hyperlink_end_index().unwrap(), -1);

    let missing = adapter.platform_node(NodeId(999));
    assert_eq!(missing.hypertext_n_links(), Err(Error::Defunct));
    assert_eq!(missing.hyperlink_is_valid(), Err(Error::Defunct));

    drop(adapter);
    assert_eq!(label.hypertext_n_links(), Err(Error::Defunct));
    assert_eq!(standalone.hyperlink_is_valid(), Err(Error::Defunct));
}

#[test]
fn hypertext_respects_boundaries_hidden_links_nested_labels_and_nested_links() {
    let mut hidden_link = make_link(Some("https://hidden.example"), &[NodeId(50)]);
    hidden_link.set_hidden();

    let (adapter, _) = build_adapter(vec![
        (NodeId(0), with_children(Role::Window, &[NodeId(1)])),
        (
            NodeId(1),
            with_children(
                Role::Document,
                &[
                    NodeId(2),
                    NodeId(4),
                    NodeId(7),
                    NodeId(9),
                    NodeId(11),
                    NodeId(13),
                ],
            ),
        ),
        // Nested Label owns its own Link at [3, 5) while contributing [0, 5) to Document.
        (
            NodeId(2),
            with_children(Role::Label, &[NodeId(20), NodeId(3)]),
        ),
        (NodeId(20), make_run("AB ")),
        (
            NodeId(3),
            make_link(Some("https://label.example"), &[NodeId(30)]),
        ),
        (NodeId(30), make_run("CD")),
        // Paragraph does not expose Text; Document owns Link(6) at [7, 9) after " " + hidden "X".
        (
            NodeId(4),
            with_children(Role::Paragraph, &[NodeId(40), NodeId(5), NodeId(6)]),
        ),
        (NodeId(40), make_run(" ")),
        (NodeId(5), hidden_link),
        (NodeId(50), make_run("X")),
        (
            NodeId(6),
            make_link(Some("https://doc.example"), &[NodeId(60)]),
        ),
        (NodeId(60), make_run("EF")),
        // Nested TextInput and Document are text boundaries: excluded from outer Document.
        (
            NodeId(7),
            with_children(Role::TextInput, &[NodeId(70), NodeId(8)]),
        ),
        (NodeId(70), make_run("in ")),
        (
            NodeId(8),
            make_link(Some("https://input.example"), &[NodeId(80)]),
        ),
        (NodeId(80), make_run("box")),
        (NodeId(9), with_children(Role::Document, &[NodeId(10)])),
        (
            NodeId(10),
            make_link(Some("https://sub.example"), &[NodeId(100)]),
        ),
        (NodeId(100), make_run("sub")),
        // Empty TextInput boundary must not leak Link(12) into outer Document.
        (NodeId(11), with_children(Role::TextInput, &[NodeId(12)])),
        (NodeId(12), make_link(Some("https://empty.example"), &[])),
        // Nested Link(14) stays folded into outermost Link(13) at [9, 12).
        (
            NodeId(13),
            make_link(Some("https://outer.example"), &[NodeId(130), NodeId(14)]),
        ),
        (NodeId(130), make_run("hi")),
        (
            NodeId(14),
            make_link(Some("https://inner.example"), &[NodeId(140)]),
        ),
        (NodeId(140), make_run("!")),
    ]);

    let doc = adapter.platform_node(NodeId(1));
    assert_eq!(doc.character_count().unwrap(), 12);
    assert_eq!(doc.hypertext_n_links().unwrap(), 2);
    assert_eq!(doc.hypertext_link(0).unwrap(), Some(NodeId(6)));
    assert_eq!(doc.hypertext_link(1).unwrap(), Some(NodeId(13)));
    assert_eq!(doc.hypertext_link_index(3).unwrap(), -1);
    assert_eq!(doc.hypertext_link_index(6).unwrap(), -1);
    assert_eq!(doc.hypertext_link_index(7).unwrap(), 0);
    assert_eq!(doc.hypertext_link_index(11).unwrap(), 1);
    assert_eq!(doc.text(7, 9).unwrap(), "EF");
    assert_eq!(doc.text(9, 12).unwrap(), "hi!");

    assert_eq!(
        adapter
            .platform_node(NodeId(5))
            .hyperlink_start_index()
            .unwrap(),
        -1
    );
    assert_eq!(
        adapter
            .platform_node(NodeId(6))
            .hyperlink_start_index()
            .unwrap(),
        7
    );
    assert_eq!(
        adapter
            .platform_node(NodeId(6))
            .hyperlink_end_index()
            .unwrap(),
        9
    );
    assert_eq!(
        adapter
            .platform_node(NodeId(13))
            .hyperlink_start_index()
            .unwrap(),
        9
    );
    assert_eq!(
        adapter
            .platform_node(NodeId(13))
            .hyperlink_end_index()
            .unwrap(),
        12
    );
    assert_eq!(
        adapter
            .platform_node(NodeId(14))
            .hyperlink_start_index()
            .unwrap(),
        -1
    );

    let label = adapter.platform_node(NodeId(2));
    assert_eq!(label.hypertext_n_links().unwrap(), 1);
    assert_eq!(label.hypertext_link(0).unwrap(), Some(NodeId(3)));
    assert_eq!(label.text(3, 5).unwrap(), "CD");
    assert_eq!(
        adapter
            .platform_node(NodeId(3))
            .hyperlink_start_index()
            .unwrap(),
        3
    );
    assert_eq!(
        adapter
            .platform_node(NodeId(3))
            .hyperlink_end_index()
            .unwrap(),
        5
    );

    assert_eq!(
        adapter
            .platform_node(NodeId(7))
            .hypertext_n_links()
            .unwrap(),
        1
    );
    assert_eq!(
        adapter
            .platform_node(NodeId(8))
            .hyperlink_start_index()
            .unwrap(),
        3
    );
    assert_eq!(
        adapter
            .platform_node(NodeId(8))
            .hyperlink_end_index()
            .unwrap(),
        6
    );

    assert_eq!(
        adapter
            .platform_node(NodeId(9))
            .hypertext_n_links()
            .unwrap(),
        1
    );
    assert_eq!(
        adapter
            .platform_node(NodeId(10))
            .hyperlink_start_index()
            .unwrap(),
        0
    );
    assert_eq!(
        adapter
            .platform_node(NodeId(10))
            .hyperlink_end_index()
            .unwrap(),
        3
    );

    assert!(
        !adapter
            .platform_node(NodeId(11))
            .interfaces()
            .unwrap()
            .contains(Interface::Hypertext)
    );
    assert_eq!(
        adapter
            .platform_node(NodeId(12))
            .hyperlink_start_index()
            .unwrap(),
        -1
    );
}

#[test]
fn hypertext_registers_and_unregisters_on_incremental_updates_and_handles_long_text() {
    let mut long_field = with_children(Role::MultilineTextInput, &[NodeId(11)]);
    long_field.set_value("hello world");
    let pos = TextPosition {
        node: NodeId(10),
        character_index: 0,
    };
    long_field.set_text_selection(TextSelection {
        anchor: pos,
        focus: pos,
    });

    let (mut adapter, log) = build_adapter(vec![
        (
            NodeId(0),
            with_children(Role::Window, &[NodeId(1), NodeId(10)]),
        ),
        (NodeId(1), with_children(Role::Label, &[NodeId(2)])),
        (NodeId(2), make_run("hello ")),
        (NodeId(10), long_field),
        (NodeId(11), make_link(Some("https://long.example"), &[])),
    ]);

    let lt = adapter.platform_node(NodeId(10));
    assert!(lt.supports_text().unwrap());
    assert!(lt.interfaces().unwrap().contains(Interface::Hypertext));
    assert_eq!(lt.hypertext_n_links().unwrap(), 1);
    assert_eq!(lt.hypertext_link(0).unwrap(), Some(NodeId(11)));
    assert_eq!(lt.hypertext_link_index(0).unwrap(), -1);
    assert_eq!(
        adapter
            .platform_node(NodeId(11))
            .hyperlink_start_index()
            .unwrap(),
        -1
    );

    let label = adapter.platform_node(NodeId(1));
    assert!(!label.interfaces().unwrap().contains(Interface::Hypertext));
    log.lock().unwrap().clear();

    adapter.update(incremental(vec![
        (
            NodeId(1),
            with_children(Role::Label, &[NodeId(2), NodeId(3)]),
        ),
        (
            NodeId(3),
            make_link(Some("https://example.com"), &[NodeId(4)]),
        ),
        (NodeId(4), make_run("world")),
    ]));
    assert!(label.interfaces().unwrap().contains(Interface::Hypertext));
    assert!(log.lock().unwrap().iter().any(|sig| matches!(
        sig,
        TestSignal::RegisterInterfaces { id, interfaces }
            if *id == NodeId(1) && interfaces.contains(Interface::Hypertext)
    )));
    assert_eq!(label.hypertext_link_index(6).unwrap(), 0);
    log.lock().unwrap().clear();

    adapter.update(incremental(vec![(
        NodeId(1),
        with_children(Role::Label, &[NodeId(2)]),
    )]));
    assert!(!label.interfaces().unwrap().contains(Interface::Hypertext));
    assert!(log.lock().unwrap().iter().any(|sig| matches!(
        sig,
        TestSignal::UnregisterInterfaces { id, interfaces }
            if *id == NodeId(1) && interfaces.contains(Interface::Hypertext)
    )));
}

#[test]
fn nested_excluded_text_is_not_bridged_by_link_index_or_hyperlink_span() {
    let mut hidden_wrap = with_children(Role::GenericContainer, &[NodeId(22)]);
    hidden_wrap.set_hidden();
    let (adapter, _) = build_adapter(vec![
        (NodeId(0), with_children(Role::Window, &[NodeId(1)])),
        (
            NodeId(1),
            with_children(Role::Document, &[NodeId(2), NodeId(20)]),
        ),
        (
            NodeId(2),
            make_link(
                Some("https://outer.example"),
                &[NodeId(3), NodeId(4), NodeId(6)],
            ),
        ),
        (NodeId(3), make_run("A")),
        (NodeId(4), with_children(Role::Label, &[NodeId(5)])),
        (NodeId(5), make_run("B")),
        (NodeId(6), make_run("C")),
        (
            NodeId(20),
            make_link(
                Some("https://hid.example"),
                &[NodeId(21), NodeId(23), NodeId(24)],
            ),
        ),
        (NodeId(21), make_run("X")),
        (NodeId(23), hidden_wrap),
        (NodeId(22), make_run("Y")),
        (NodeId(24), make_run("Z")),
    ]);

    let doc = adapter.platform_node(NodeId(1));
    assert_eq!(doc.text(0, 6).unwrap(), "ABCXYZ");
    assert_eq!(doc.hypertext_n_links().unwrap(), 2);
    assert_eq!(doc.hypertext_link_index(0).unwrap(), 0);
    assert_eq!(doc.hypertext_link_index(1).unwrap(), -1);
    assert_eq!(doc.hypertext_link_index(2).unwrap(), 0);
    assert_eq!(doc.hypertext_link_index(3).unwrap(), 1);
    assert_eq!(doc.hypertext_link_index(4).unwrap(), -1);
    assert_eq!(doc.hypertext_link_index(5).unwrap(), 1);
    assert_eq!(doc.hypertext_link_index(6).unwrap(), -1);
    for id in [NodeId(2), NodeId(20)] {
        let link = adapter.platform_node(id);
        assert_eq!(link.hyperlink_start_index().unwrap(), -1);
        assert_eq!(link.hyperlink_end_index().unwrap(), -1);
    }
}

#[test]
fn reconciles_unchanged_ancestor_document_hypertext_on_descendant_link_changes() {
    let (mut adapter, log) = build_adapter(vec![
        (NodeId(0), with_children(Role::Window, &[NodeId(1)])),
        (NodeId(1), with_children(Role::Document, &[NodeId(2)])),
        (NodeId(2), with_children(Role::Paragraph, &[NodeId(10)])),
        (NodeId(10), make_run("hi ")),
    ]);
    let doc = adapter.platform_node(NodeId(1));
    let count_reg = || {
        log.lock()
            .unwrap()
            .iter()
            .filter(|s| {
                matches!(
                    s,
                    TestSignal::RegisterInterfaces { id, interfaces }
                        if *id == NodeId(1) && interfaces.contains(Interface::Hypertext)
                )
            })
            .count()
    };
    let count_unreg = || {
        log.lock()
            .unwrap()
            .iter()
            .filter(|s| {
                matches!(
                    s,
                    TestSignal::UnregisterInterfaces { id, interfaces }
                        if *id == NodeId(1) && interfaces.contains(Interface::Hypertext)
                )
            })
            .count()
    };
    assert!(!doc.interfaces().unwrap().contains(Interface::Hypertext));
    log.lock().unwrap().clear();

    // Add Link under unchanged Document -> Paragraph.
    adapter.update(incremental(vec![
        (
            NodeId(2),
            with_children(Role::Paragraph, &[NodeId(10), NodeId(3)]),
        ),
        (
            NodeId(3),
            make_link(Some("https://a.example"), &[NodeId(4)]),
        ),
        (NodeId(4), make_run("a")),
    ]));
    assert_eq!((count_reg(), count_unreg()), (1, 0));
    log.lock().unwrap().clear();

    // Adding a second Link does not emit a duplicate registration.
    adapter.update(incremental(vec![
        (
            NodeId(2),
            with_children(Role::Paragraph, &[NodeId(10), NodeId(3), NodeId(5)]),
        ),
        (
            NodeId(5),
            make_link(Some("https://b.example"), &[NodeId(6)]),
        ),
        (NodeId(6), make_run("b")),
    ]));
    assert_eq!((count_reg(), count_unreg()), (0, 0));
    log.lock().unwrap().clear();

    // Hide the first Link and remove the second; Document stays unchanged yet unregisters once.
    let mut hidden_link = make_link(Some("https://a.example"), &[NodeId(4)]);
    hidden_link.set_hidden();
    adapter.update(incremental(vec![
        (
            NodeId(2),
            with_children(Role::Paragraph, &[NodeId(10), NodeId(3)]),
        ),
        (NodeId(3), hidden_link),
    ]));
    assert_eq!((count_reg(), count_unreg()), (0, 1));
    log.lock().unwrap().clear();

    // Unhide Link, then change its role to Button while both Paragraph and Document stay unchanged.
    adapter.update(incremental(vec![(
        NodeId(3),
        make_link(Some("https://a.example"), &[NodeId(4)]),
    )]));
    assert_eq!((count_reg(), count_unreg()), (1, 0));
    log.lock().unwrap().clear();

    adapter.update(incremental(vec![(
        NodeId(3),
        with_children(Role::Button, &[NodeId(4)]),
    )]));
    assert_eq!((count_reg(), count_unreg()), (0, 1));
    log.lock().unwrap().clear();

    // Restore Link role, then remove it from Paragraph.
    adapter.update(incremental(vec![(
        NodeId(3),
        make_link(Some("https://a.example"), &[NodeId(4)]),
    )]));
    assert_eq!((count_reg(), count_unreg()), (1, 0));
    log.lock().unwrap().clear();

    adapter.update(incremental(vec![(
        NodeId(2),
        with_children(Role::Paragraph, &[NodeId(10)]),
    )]));
    assert_eq!((count_reg(), count_unreg()), (0, 1));
}
