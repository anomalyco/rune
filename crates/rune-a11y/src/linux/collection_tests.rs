//! Daemonless unit tests for Linux AT-SPI2 `org.a11y.atspi.Collection` wire decoding,
//! introspection, interface advertisement, `MatchRule` predicates, traversal, and error paths.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use rune_dbus::{
    DbusDecode, DbusEncode, Decoder, EncodedBody, Encoder, Interface as DbusInterface, ObjectPath,
    Value, VarDict, fdo,
};

use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{Action, ActionHandler, ActionRequest, CustomAction, Role, Toggled};

use super::adapter::{EventSink, TreeAdapter, next_adapter_id};
use super::collection::{
    MATCH_RULE_SIGNATURE, MatchRule, MatchType, SortOrder as S, TreeTraversalType as T,
};
use super::context::{ActionHandlerMutex, AppContext};
use super::interfaces::CollectionInterface;
use super::wire::{
    AtspiRole, Interface, InterfaceSet, ObjectAddress, ObjectId, State, WindowBounds,
};

impl Default for MatchRule {
    fn default() -> Self {
        Self {
            states: Vec::new(),
            state_match_type: MatchType::All,
            attributes: Vec::new(),
            attribute_match_type: MatchType::All,
            roles: Vec::new(),
            role_match_type: MatchType::All,
            interfaces: Vec::new(),
            interface_match_type: MatchType::All,
            invert: false,
        }
    }
}

impl DbusEncode for MatchRule {
    fn write_signature(out: &mut String) {
        out.push_str(MATCH_RULE_SIGNATURE);
    }
    fn alignment() -> usize {
        8
    }
    fn encode(&self, enc: &mut Encoder) -> rune_dbus::Result<()> {
        let mut grouped: BTreeMap<&str, String> = BTreeMap::new();
        for (key, value) in &self.attributes {
            let escaped = value.replace('\\', r"\\").replace(':', r"\:");
            grouped
                .entry(key.as_str())
                .and_modify(|s| {
                    s.push(':');
                    s.push_str(&escaped);
                })
                .or_insert(escaped);
        }
        enc.write_struct(|enc| {
            self.states.encode(enc)?;
            enc.write_i32(self.state_match_type as i32);
            grouped.encode(enc)?;
            enc.write_i32(self.attribute_match_type as i32);
            self.roles.encode(enc)?;
            enc.write_i32(self.role_match_type as i32);
            self.interfaces.encode(enc)?;
            enc.write_i32(self.interface_match_type as i32);
            enc.write_bool(self.invert);
            Ok(())
        })
    }
}

struct NoopActionHandler;
impl ActionHandler for NoopActionHandler {
    fn do_action(&mut self, _request: ActionRequest) {}
}

fn ids(xs: &[u64]) -> Vec<NodeId> {
    xs.iter().copied().map(NodeId).collect()
}

fn build_adapter(nodes: Vec<(u64, Node)>) -> TreeAdapter {
    let app_context = AppContext::new(None);
    TreeAdapter::new(
        next_adapter_id(),
        &app_context,
        EventSink::Test(Arc::new(Mutex::new(Vec::new()))),
        TreeUpdate {
            nodes: nodes.into_iter().map(|(id, n)| (NodeId(id), n)).collect(),
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        true,
        WindowBounds::default(),
        Arc::new(ActionHandlerMutex::new(NoopActionHandler)),
    )
}

fn node_path(adapter: &TreeAdapter, id: u64) -> ObjectPath {
    ObjectId::Node {
        adapter: adapter.id(),
        node: NodeId(id),
    }
    .path()
}

fn bitset(bits: &[u32]) -> Vec<i32> {
    let Some(&max_bit) = bits.iter().max() else {
        return Vec::new();
    };
    let mut words = vec![0i32; (max_bit / 32) as usize + 1];
    for &bit in bits {
        words[(bit / 32) as usize] |= (1u32 << (bit % 32)) as i32;
    }
    words
}

fn role_rule(roles: &[AtspiRole], kind: MatchType) -> MatchRule {
    let bits: Vec<u32> = roles.iter().map(|&r| r as u32).collect();
    MatchRule {
        roles: bitset(&bits),
        role_match_type: kind,
        ..MatchRule::default()
    }
}

fn decode_ids(adapter: &TreeAdapter, bus: &str, body: &EncodedBody) -> Vec<u64> {
    assert_eq!(body.signature.as_str(), "a(so)");
    let mut dec = Decoder::new(&body.bytes, false, &[]);
    Vec::<ObjectAddress>::decode(&mut dec)
        .unwrap()
        .into_iter()
        .map(|addr| {
            assert_eq!(addr.bus_name, bus);
            match ObjectId::from_path(addr.path.as_str()) {
                Some(ObjectId::Node { adapter: a, node }) => {
                    assert_eq!(a, adapter.id());
                    node.0
                }
                other => panic!("unexpected object reference: {other:?}"),
            }
        })
        .collect()
}

fn decode_addr(body: &EncodedBody) -> ObjectAddress {
    assert_eq!(body.signature.as_str(), "(so)");
    let mut dec = Decoder::new(&body.bytes, false, &[]);
    ObjectAddress::decode(&mut dec).unwrap()
}

fn call_matches(
    iface: &CollectionInterface,
    rule: &MatchRule,
    sort: u32,
    count: i32,
    traverse: bool,
) -> fdo::Result<EncodedBody> {
    let body = EncodedBody::encode(&(rule.clone(), sort, count, traverse)).unwrap();
    assert_eq!(body.signature.as_str(), "(aiia{ss}iaiiasib)uib");
    iface.dispatch("GetMatches", &mut Decoder::new(&body.bytes, false, &[]))
}

fn call_from(
    iface: &CollectionInterface,
    cur: &ObjectPath,
    rule: &MatchRule,
    sort: u32,
    tree: u32,
    count: i32,
    traverse: bool,
) -> fdo::Result<EncodedBody> {
    let body =
        EncodedBody::encode(&(cur.clone(), rule.clone(), sort, tree, count, traverse)).unwrap();
    assert_eq!(body.signature.as_str(), "o(aiia{ss}iaiiasib)uuib");
    iface.dispatch("GetMatchesFrom", &mut Decoder::new(&body.bytes, false, &[]))
}

fn call_to(
    iface: &CollectionInterface,
    cur: &ObjectPath,
    rule: &MatchRule,
    sort: u32,
    tree: u32,
    limit_scope: bool,
    count: i32,
    traverse: bool,
) -> fdo::Result<EncodedBody> {
    let args = (
        cur.clone(),
        rule.clone(),
        sort,
        tree,
        limit_scope,
        count,
        traverse,
    );
    let body = EncodedBody::encode(&args).unwrap();
    assert_eq!(body.signature.as_str(), "o(aiia{ss}iaiiasib)uubib");
    iface.dispatch("GetMatchesTo", &mut Decoder::new(&body.bytes, false, &[]))
}

fn call_active(iface: &CollectionInterface) -> fdo::Result<EncodedBody> {
    iface.dispatch("GetActiveDescendant", &mut Decoder::new(&[], false, &[]))
}

fn err_name<T>(res: fdo::Result<T>) -> String {
    match res {
        Err(err) => err.name.into_owned(),
        Ok(_) => panic!("expected Err"),
    }
}

fn raw_get_matches(state_mt: i32, attrs: &[(&str, &str)], attr_mt: i32) -> Vec<u8> {
    let map: BTreeMap<&str, &str> = attrs.iter().copied().collect();
    let empty_i: &[i32] = &[];
    let empty_s: &[&str] = &[];
    let mut enc = Encoder::new();
    enc.write_struct(|enc| {
        empty_i.encode(enc)?;
        enc.write_i32(state_mt);
        map.encode(enc)?;
        enc.write_i32(attr_mt);
        empty_i.encode(enc)?;
        enc.write_i32(1);
        empty_s.encode(enc)?;
        enc.write_i32(1);
        enc.write_bool(false);
        Ok(())
    })
    .unwrap();
    enc.write_u32(1);
    enc.write_i32(0);
    enc.write_bool(true);
    enc.into_bytes()
}

fn container(role: Role, children: &[u64]) -> Node {
    let mut n = Node::new(role);
    n.set_children(ids(children));
    n
}

fn heading(level: usize) -> Node {
    let mut h = Node::new(Role::Heading);
    h.set_level(level);
    h
}

fn make_section_doc() -> TreeAdapter {
    // Window(0) -> [OutsideBtn(1), Doc(2) -> [SecA(3)->[H1(4),H2(5)], SecB(6)->[H3(7),H4(8)], SecC(9)->[H5(10)]]]
    build_adapter(vec![
        (0, container(Role::Window, &[1, 2])),
        (1, Node::new(Role::Button)),
        (2, container(Role::Document, &[3, 6, 9])),
        (3, container(Role::Section, &[4, 5])),
        (4, heading(0)),
        (5, heading(0)),
        (6, container(Role::Section, &[7, 8])),
        (7, heading(0)),
        (8, heading(0)),
        (9, container(Role::Section, &[10])),
        (10, heading(0)),
    ])
}

#[test]
fn collection_interface_advertised_on_container_roles_only() {
    let containers = [
        Role::Document,
        Role::RootWebArea,
        Role::Window,
        Role::Main,
        Role::Region,
        Role::Dialog,
        Role::AlertDialog,
        Role::ScrollView,
        Role::Table,
        Role::List,
        Role::Tree,
    ];
    let leaves = [
        Role::Button,
        Role::Heading,
        Role::Label,
        Role::CheckBox,
        Role::TextInput,
        Role::Link,
        Role::Paragraph,
        Role::ListItem,
        Role::TreeItem,
    ];
    let mut child_ids = Vec::new();
    let mut nodes = Vec::new();
    for (idx, role) in containers.into_iter().chain(leaves).enumerate() {
        let id = idx as u64 + 1;
        child_ids.push(id);
        nodes.push((id, Node::new(role)));
    }
    nodes.insert(0, (0, container(Role::Window, &child_ids)));
    let adapter = build_adapter(nodes);
    let has_col = |id: u64| {
        adapter
            .platform_node(NodeId(id))
            .interfaces()
            .unwrap()
            .contains(Interface::Collection)
    };

    assert!(has_col(0));
    for (i, role) in containers.iter().enumerate() {
        assert!(has_col(i as u64 + 1), "{role:?} must advertise Collection");
    }
    let leaf0 = containers.len() as u64 + 1;
    for (i, role) in leaves.iter().enumerate() {
        assert!(
            !has_col(leaf0 + i as u64),
            "{role:?} must not advertise Collection"
        );
    }

    assert_eq!(
        Interface::Collection.as_dbus_name(),
        "org.a11y.atspi.Collection"
    );
    let encoded = EncodedBody::encode(&(InterfaceSet::new(Interface::Collection),)).unwrap();
    let got = Vec::<String>::decode(&mut Decoder::new(&encoded.bytes, false, &[])).unwrap();
    assert_eq!(got, ["org.a11y.atspi.Collection"]);

    let btn = CollectionInterface::new(":1.1".to_owned(), adapter.platform_node(NodeId(leaf0)));
    assert_eq!(
        err_name(call_matches(
            &btn,
            &MatchRule::default(),
            S::Canonical as u32,
            0,
            true
        )),
        fdo::ERR_UNKNOWN_OBJECT
    );
    assert_eq!(err_name(call_active(&btn)), fdo::ERR_UNKNOWN_OBJECT);
    assert_eq!(
        err_name(btn.get_property("version").unwrap()),
        fdo::ERR_UNKNOWN_OBJECT
    );
}

#[test]
fn collection_wire_signatures_introspection_and_validation() {
    let adapter = make_section_doc();
    let iface = CollectionInterface::new(":1.9".to_owned(), adapter.platform_node(NodeId(2)));

    assert_eq!(iface.name(), "org.a11y.atspi.Collection");
    assert_eq!(
        iface.get_property("version").unwrap().unwrap(),
        Value::U32(1)
    );
    assert!(iface.get_property("Missing").is_none());
    let mut props = VarDict::new();
    iface.get_all_properties(&mut props);
    assert_eq!(props.get("version"), Some(&Value::U32(1)));

    assert_eq!(
        iface.expected_method_signature("GetMatches"),
        Some("(aiia{ss}iaiiasib)uib")
    );
    assert_eq!(
        iface.expected_method_signature("GetMatchesTo"),
        Some("o(aiia{ss}iaiiasib)uubib")
    );
    assert_eq!(
        iface.expected_method_signature("GetMatchesFrom"),
        Some("o(aiia{ss}iaiiasib)uuib")
    );
    assert_eq!(
        iface.expected_method_signature("GetActiveDescendant"),
        Some("")
    );
    assert_eq!(iface.expected_method_signature("IsAncestorOf"), None);
    assert_eq!(iface.expected_method_signature("FreeMatchRule"), None);

    let mut xml = String::new();
    iface.introspect_xml(&mut xml);
    for needle in [
        r#"<method name="GetMatches">"#,
        r#"<method name="GetMatchesTo">"#,
        r#"<method name="GetMatchesFrom">"#,
        r#"<method name="GetActiveDescendant">"#,
        r#"type="(aiia{ss}iaiiasib)""#,
        r#"type="a(so)""#,
        r#"type="(so)""#,
        r#"<property name="version" type="u" access="read"/>"#,
    ] {
        assert!(
            xml.contains(needle),
            "missing introspection snippet: {needle}"
        );
    }

    let mut empty = Decoder::new(&[], false, &[]);
    assert_eq!(
        err_name(iface.dispatch("Unknown", &mut empty)),
        fdo::ERR_UNKNOWN_METHOD
    );

    let bad_mt = raw_get_matches(99, &[], 1);
    assert_eq!(
        err_name(iface.dispatch("GetMatches", &mut Decoder::new(&bad_mt, false, &[]))),
        fdo::ERR_INVALID_ARGS
    );
    assert_eq!(
        err_name(call_matches(&iface, &MatchRule::default(), 99, 0, true)),
        fdo::ERR_INVALID_ARGS
    );
    let p4 = node_path(&adapter, 4);
    assert_eq!(
        err_name(call_from(
            &iface,
            &p4,
            &MatchRule::default(),
            1,
            99,
            0,
            true
        )),
        fdo::ERR_INVALID_ARGS
    );
    assert_eq!(
        err_name(call_to(
            &iface,
            &p4,
            &MatchRule::default(),
            1,
            99,
            false,
            0,
            true
        )),
        fdo::ERR_INVALID_ARGS
    );

    assert_eq!(
        ObjectId::from_path("/org/a11y/atspi/accessible/root"),
        Some(ObjectId::Root)
    );
    let want = ObjectId::Node {
        adapter: 0,
        node: NodeId(42),
    };
    assert_eq!(
        ObjectId::from_path("/org/a11y/atspi/accessible/0/42"),
        Some(want)
    );
    for bad in [
        "/org/a11y/atspi/null",
        "/org/a11y/atspi/accessible/+1/2",
        "/org/a11y/atspi/accessible/01/2",
        "/org/a11y/atspi/accessible/1/02",
        "/org/a11y/atspi/accessible/1/2/3",
        "/org/a11y/atspi/accessible/1/",
    ] {
        assert_eq!(ObjectId::from_path(bad), None, "expected None for {bad}");
    }
}

#[test]
fn collection_matches_roles_states_attributes_interfaces_and_invert() {
    let mut btn = Node::new(Role::Button);
    btn.add_action(Action::Click);
    btn.add_action(Action::Focus);
    let mut link = Node::new(Role::Link);
    link.add_action(Action::CustomAction);
    link.set_custom_actions(vec![CustomAction {
        id: 1,
        description: "Open".to_owned(),
    }]);
    let mut check = Node::new(Role::CheckBox);
    check.set_toggled(Toggled::True); // Checked (word 0, bit 4) + Checkable (word 1, bit 41)
    let mut input = Node::new(Role::TextInput);
    input.set_placeholder("a:b");
    let mut hidden = heading(0);
    hidden.set_hidden();

    let adapter = build_adapter(vec![
        (0, container(Role::Document, &[1, 2, 3, 4, 5, 6, 7, 8])),
        (1, heading(0)), // level="1"
        (2, heading(1)), // level="2"
        (3, btn),
        (4, link),
        (5, check),
        (6, input),
        (7, container(Role::GenericContainer, &[9])),
        (8, hidden),
        (9, Node::new(Role::Button)),
    ]);
    let bus = ":1.12";
    let iface = CollectionInterface::new(bus.to_owned(), adapter.platform_node(NodeId(0)));
    let run = |rule: &MatchRule| {
        let body = call_matches(&iface, rule, S::Canonical as u32, 0, true).unwrap();
        decode_ids(&adapter, bus, &body)
    };
    let all = [1, 2, 3, 4, 5, 6, 9];

    // Root is excluded even when matched; GenericContainer is transparent; hidden is excluded.
    assert!(run(&role_rule(&[AtspiRole::DocumentFrame], MatchType::Any)).is_empty());
    assert_eq!(run(&MatchRule::default()), all);

    // Multi-word roles (Heading=83 -> word 2, Link=88 -> word 2, Button=43 -> word 1).
    assert_eq!(
        run(&role_rule(&[AtspiRole::Heading], MatchType::All)),
        [1, 2]
    );
    assert_eq!(
        run(&role_rule(
            &[AtspiRole::Heading, AtspiRole::Link],
            MatchType::Any
        )),
        [1, 2, 4]
    );
    assert!(
        run(&role_rule(
            &[AtspiRole::Heading, AtspiRole::Link],
            MatchType::All
        ))
        .is_empty()
    );
    assert_eq!(
        run(&role_rule(
            &[AtspiRole::Heading, AtspiRole::Button],
            MatchType::None
        )),
        [4, 5, 6]
    );
    let zero_roles = |mt| MatchRule {
        roles: vec![0, 0, 0],
        role_match_type: mt,
        ..MatchRule::default()
    };
    assert!(run(&zero_roles(MatchType::Empty)).is_empty());
    assert_eq!(run(&zero_roles(MatchType::Any)), all);
    let mut inv_bad = role_rule(&[AtspiRole::Heading], MatchType::Invalid);
    inv_bad.invert = true;
    assert!(run(&inv_bad).is_empty());

    // Multi-word states (bit 4, bit 41, bit 64 out of range, bit 31 as i32::MIN).
    let st = |words, mt| MatchRule {
        states: words,
        state_match_type: mt,
        ..MatchRule::default()
    };
    assert_eq!(
        run(&st(
            bitset(&[State::Checked as u32, State::Checkable as u32]),
            MatchType::All
        )),
        [5]
    );
    assert!(run(&st(vec![0, 0, 1], MatchType::Any)).is_empty());
    assert_eq!(run(&st(vec![i32::MIN], MatchType::None)), all);

    // Attributes: case-insensitive, Orca colon-delimited multi-value, escaped colon, Empty.
    let run_raw = |attrs: &[(&str, &str)], mt: MatchType| {
        let bytes = raw_get_matches(1, attrs, mt as i32);
        let body = iface
            .dispatch("GetMatches", &mut Decoder::new(&bytes, false, &[]))
            .unwrap();
        decode_ids(&adapter, bus, &body)
    };
    assert_eq!(run_raw(&[("LEVEL", "1:2")], MatchType::Any), [1, 2]);
    assert_eq!(
        run_raw(&[("placeholder-text", r"A\:B")], MatchType::All),
        [6]
    );
    let empty_attr = MatchRule {
        attribute_match_type: MatchType::Empty,
        ..MatchRule::default()
    };
    assert_eq!(run(&empty_attr), [3, 4, 5, 9]);

    // Interfaces: short, full D-Bus name, and Action(name).
    let ifr = |specs: &[&str], mt| MatchRule {
        interfaces: specs.iter().map(|s| (*s).to_owned()).collect(),
        interface_match_type: mt,
        ..MatchRule::default()
    };
    assert_eq!(run(&ifr(&["Action(click)"], MatchType::All)), [3]);
    assert_eq!(
        run(&ifr(
            &["org.a11y.atspi.Hyperlink", "action(open)"],
            MatchType::All
        )),
        [4]
    );
    assert!(run(&ifr(&["Action()"], MatchType::Any)).is_empty());

    // Invert negates the combined predicate over visible descendants.
    let mut non_headings = role_rule(&[AtspiRole::Heading], MatchType::Any);
    non_headings.invert = true;
    assert_eq!(run(&non_headings), [3, 4, 5, 6, 9]);
}

#[test]
fn collection_sort_order_count_and_traverse() {
    let adapter = make_section_doc();
    let bus = ":1.20";
    let iface = CollectionInterface::new(bus.to_owned(), adapter.platform_node(NodeId(2)));
    let h = role_rule(&[AtspiRole::Heading], MatchType::Any);
    let all = MatchRule::default();
    let run = |rule: &MatchRule, sort: S, count: i32, traverse: bool| {
        let body = call_matches(&iface, rule, sort as u32, count, traverse).unwrap();
        decode_ids(&adapter, bus, &body)
    };

    assert_eq!(run(&h, S::Canonical, 0, true), [4, 5, 7, 8, 10]);
    assert_eq!(run(&h, S::Flow, 0, true), [4, 5, 7, 8, 10]);
    assert_eq!(run(&h, S::ReverseCanonical, 0, true), [10, 8, 7, 5, 4]);
    assert_eq!(run(&h, S::ReverseFlow, 2, true), [10, 8]);
    assert_eq!(run(&h, S::Canonical, 2, true), [4, 5]);
    assert!(run(&h, S::Canonical, -1, true).is_empty());
    assert!(run(&h, S::Invalid, 0, true).is_empty());
    assert!(run(&h, S::Tab, 0, true).is_empty());
    assert!(run(&h, S::ReverseTab, 0, true).is_empty());

    let fwd = run(&all, S::Canonical, 0, true);
    let mut rev = run(&all, S::ReverseCanonical, 0, true);
    rev.reverse();
    assert_eq!(fwd, rev);

    // `traverse == false` inspects only direct children (never descends into child subtrees).
    assert_eq!(run(&all, S::Canonical, 0, false), [3, 6, 9]);
    assert_eq!(run(&all, S::ReverseCanonical, 0, false), [9, 6, 3]);
    assert!(run(&h, S::Canonical, 0, false).is_empty());
}

#[test]
fn collection_get_matches_from_and_to_and_bounds() {
    let adapter = make_section_doc();
    let bus = ":1.33";
    let iface = CollectionInterface::new(bus.to_owned(), adapter.platform_node(NodeId(2)));
    let all = MatchRule::default();
    let from = |cur: u64, sort: S, tree: T, count: i32, trav: bool| {
        let p = node_path(&adapter, cur);
        decode_ids(
            &adapter,
            bus,
            &call_from(&iface, &p, &all, sort as u32, tree as u32, count, trav).unwrap(),
        )
    };
    let to = |cur: u64, sort: S, tree: T, lim: bool, count: i32, trav: bool| {
        let p = node_path(&adapter, cur);
        decode_ids(
            &adapter,
            bus,
            &call_to(&iface, &p, &all, sort as u32, tree as u32, lim, count, trav).unwrap(),
        )
    };

    assert_eq!(from(3, S::Canonical, T::RestrictChildren, 0, true), [4, 5]);
    assert_eq!(from(4, S::Canonical, T::RestrictSibling, 0, true), [5]);
    assert!(from(2, S::Canonical, T::RestrictSibling, 0, true).is_empty());
    assert_eq!(
        from(4, S::Canonical, T::InOrder, 0, true),
        [5, 6, 7, 8, 9, 10]
    );
    assert_eq!(
        from(4, S::ReverseCanonical, T::InOrder, 3, true),
        [10, 9, 8]
    );
    assert_eq!(from(3, S::Canonical, T::InOrder, 0, false), [6, 9]);
    assert_eq!(from(2, S::Canonical, T::InOrder, 0, false), [3, 6, 9]);

    // `InOrder` walks backward from `current` (matching `atk-adaptor`'s `GetMatchesInBackOrder`):
    // `count = 1` returns the immediately preceding node `[7]` (not `[3]`), `Canonical` / `Flow`
    // stays nearest-first, and `ReverseCanonical` / `ReverseFlow` reverses the collected slice.
    assert_eq!(to(8, S::Canonical, T::InOrder, false, 1, true), [7]);
    assert_eq!(to(8, S::Canonical, T::InOrder, false, 2, true), [7, 6]);
    assert_eq!(
        to(8, S::Canonical, T::InOrder, false, 0, true),
        [7, 6, 5, 4, 3]
    );
    assert_eq!(to(8, S::Flow, T::InOrder, false, 2, true), [7, 6]);
    assert_eq!(to(8, S::ReverseCanonical, T::InOrder, false, 1, true), [7]);
    assert_eq!(
        to(8, S::ReverseCanonical, T::InOrder, false, 2, true),
        [6, 7]
    );
    assert_eq!(
        to(8, S::ReverseCanonical, T::InOrder, false, 0, true),
        [3, 4, 5, 6, 7]
    );
    assert_eq!(to(8, S::ReverseFlow, T::InOrder, false, 2, true), [6, 7]);
    assert_eq!(to(8, S::Canonical, T::InOrder, true, 0, true), [7]);
    assert_eq!(to(8, S::Canonical, T::InOrder, true, 2, true), [7]);
    assert_eq!(to(9, S::Canonical, T::InOrder, true, 2, true), [8, 7]);

    // `RestrictChildren` and `RestrictSibling` collect forward from the scope root up to
    // `current` and reverse only for `Canonical` / `Flow` (matching `atk-adaptor`'s `GetMatchesTo`).
    assert_eq!(
        to(8, S::Canonical, T::RestrictChildren, false, 1, true),
        [3]
    );
    assert_eq!(
        to(8, S::Canonical, T::RestrictChildren, false, 2, true),
        [4, 3]
    );
    assert_eq!(
        to(8, S::Canonical, T::RestrictChildren, false, 0, true),
        [7, 6, 5, 4, 3]
    );
    assert_eq!(
        to(8, S::ReverseCanonical, T::RestrictSibling, false, 2, true),
        [3, 4]
    );
    assert_eq!(
        to(8, S::ReverseCanonical, T::RestrictSibling, false, 0, true),
        [3, 4, 5, 6, 7]
    );
    assert_eq!(to(8, S::Canonical, T::RestrictChildren, true, 0, true), [7]);
    assert_eq!(to(8, S::Canonical, T::RestrictSibling, true, 0, true), [7]);

    // Shallow `GetMatchesTo` includes ancestor `SecB(6)` and stops before later sibling `SecC(9)`.
    assert_eq!(to(8, S::Canonical, T::InOrder, false, 1, false), [6]);
    assert_eq!(to(8, S::Canonical, T::InOrder, false, 0, false), [6, 3]);
    assert_eq!(
        to(8, S::ReverseCanonical, T::InOrder, false, 0, false),
        [3, 6]
    );
    assert_eq!(
        to(8, S::Canonical, T::RestrictChildren, false, 1, false),
        [3]
    );
    assert_eq!(
        to(8, S::Canonical, T::RestrictChildren, false, 0, false),
        [6, 3]
    );
    assert_eq!(
        to(8, S::ReverseCanonical, T::RestrictSibling, false, 0, false),
        [3, 6]
    );
    assert!(to(3, S::Canonical, T::InOrder, false, 0, true).is_empty());
    assert!(to(2, S::Canonical, T::InOrder, false, 0, true).is_empty());
    // Node outside `Doc(2)` returns empty rather than leaking siblings.
    assert!(from(1, S::Canonical, T::InOrder, 0, true).is_empty());
    assert!(to(1, S::Canonical, T::InOrder, false, 0, true).is_empty());

    let foreign = ObjectId::Node {
        adapter: adapter.id() + 999,
        node: NodeId(4),
    }
    .path();
    for bad in [
        node_path(&adapter, 999),
        foreign,
        ObjectId::Root.path(),
        ObjectPath::from_static("/org/a11y/atspi/null"),
    ] {
        assert_eq!(
            err_name(call_from(&iface, &bad, &all, 1, 2, 0, true)),
            fdo::ERR_UNKNOWN_OBJECT
        );
        assert_eq!(
            err_name(call_to(&iface, &bad, &all, 1, 2, false, 0, true)),
            fdo::ERR_UNKNOWN_OBJECT
        );
    }
}

#[test]
fn collection_get_active_descendant_and_defunct() {
    let mut tree = container(Role::Tree, &[4, 5, 6]);
    tree.set_active_descendant(NodeId(4));
    let mut item1 = Node::new(Role::TreeItem);
    item1.set_active_descendant(NodeId(5));
    let mut item2 = Node::new(Role::TreeItem);
    item2.set_active_descendant(NodeId(4)); // cycle back to item1
    let mut hidden_item = Node::new(Role::TreeItem);
    hidden_item.set_hidden();
    let mut list_bad = Node::new(Role::List);
    list_bad.set_active_descendant(NodeId(7)); // outside list_bad

    let adapter = build_adapter(vec![
        (0, container(Role::Window, &[1, 2, 3, 7])),
        (1, tree),
        (2, Node::new(Role::List)),
        (3, list_bad),
        (4, item1),
        (5, item2),
        (6, hidden_item),
        (7, Node::new(Role::ListItem)),
    ]);
    let bus = ":1.44";
    let tree_if = CollectionInterface::new(bus.to_owned(), adapter.platform_node(NodeId(1)));
    let want = ObjectId::Node {
        adapter: adapter.id(),
        node: NodeId(5),
    }
    .to_address(bus);
    assert_eq!(decode_addr(&call_active(&tree_if).unwrap()), want);

    let empty_if = CollectionInterface::new(bus.to_owned(), adapter.platform_node(NodeId(2)));
    assert_eq!(
        decode_addr(&call_active(&empty_if).unwrap()),
        ObjectAddress::null()
    );

    let bad_if = CollectionInterface::new(bus.to_owned(), adapter.platform_node(NodeId(3)));
    assert_eq!(
        decode_addr(&call_active(&bad_if).unwrap()),
        ObjectAddress::null()
    );

    let stale = node_path(&adapter, 4);
    drop(adapter);
    assert_eq!(
        err_name(call_matches(&tree_if, &MatchRule::default(), 1, 0, true)),
        fdo::ERR_UNKNOWN_OBJECT
    );
    assert_eq!(err_name(call_active(&tree_if)), fdo::ERR_UNKNOWN_OBJECT);
    assert_eq!(
        err_name(call_from(
            &tree_if,
            &stale,
            &MatchRule::default(),
            1,
            2,
            0,
            true
        )),
        fdo::ERR_UNKNOWN_OBJECT
    );
}
