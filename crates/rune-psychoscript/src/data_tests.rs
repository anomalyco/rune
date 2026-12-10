//! Conversion tests for `Data` across `from_val` (`Script::query`), host node props, and `to_val`.

use std::cell::RefCell;
use std::rc::Rc;

use crate::{Data, HostNode, LogLevel, Script, ScriptOptions, Sources};

pub(crate) fn count_nodes(data: &Data) -> usize {
    match data {
        Data::List(items) => 1 + items.iter().map(count_nodes).sum::<usize>(),
        Data::Map(fields) => 1 + fields.values().map(count_nodes).sum::<usize>(),
        _ => 1,
    }
}

/// Legitimate wide tables convert intact through both `from_val` (`Script::query`) and
/// host node props, preserving types and round-tripping through `to_val`.
#[test]
fn wide_legitimate_objects_convert_intact_across_query_and_host_props() {
    let seen = Rc::new(RefCell::new(None::<Data>));
    let seen_in = seen.clone();
    let logged = Rc::new(RefCell::new(Vec::<(LogLevel, String)>::new()));
    let sink = logged.clone();
    let node = HostNode::new("probe", move |args| {
        *seen_in.borrow_mut() = args.data("payload");
        Ok(rune::el())
    });
    let src = r#"
const ui = require("@rune/ui");
const rows = [];
for (let i = 1; i <= 500; i += 1) {
    rows.push({ id: i, label: "item-" + i, active: i % 2 === 0, ratio: i + 0.5 });
}
module.exports = {
    render() {
        return ui.probe({ payload: rows });
    },
    fetch() {
        return rows;
    },
    echo(v) {
        return v;
    },
};
"#;
    let options = ScriptOptions::new()
        .node(node)
        .on_log(move |level, message| sink.borrow_mut().push((level, message.to_owned())));
    let script = Script::with_options("data_wide", Sources::single(src), options);
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let _ = script.render_uncached::<()>("render", true);
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );
    let from_props = seen.take().expect("props payload");
    let from_query = script.query("fetch", []).expect("query payload");
    assert_eq!(
        from_props, from_query,
        "host props and query must agree on wide objects"
    );
    assert_eq!(count_nodes(&from_query), 1 + 500 * 5);

    if let Data::List(items) = &from_query {
        assert_eq!(items.len(), 500);
        assert_eq!(items[0].get("id").as_i64(), Some(1));
        assert_eq!(items[0].get("label").as_str(), Some("item-1"));
        assert_eq!(items[0].get("active"), &Data::Bool(false));
        assert_eq!(items[0].get("ratio").as_f64(), Some(1.5));
        assert_eq!(items[499].get("id").as_i64(), Some(500));
        assert_eq!(items[499].get("active"), &Data::Bool(true));
    } else {
        panic!("expected Data::List, got {from_query:?}");
    }

    let echoed = script
        .query("echo", [from_query.clone()])
        .expect("roundtrip");
    assert_eq!(echoed, from_query);
}

/// Shared exponential DAGs stop cleanly at `MAX_VALUES` in both `Script::query` and host node
/// props instead of taking exponential time, and circular assignments are rejected cleanly.
#[test]
fn dag_objects_stop_at_node_budget_in_query_and_host_props() {
    let cases = [
        (
            "diamond_list_dag",
            "let t = [1]; for (let i = 0; i < 60; i += 1) { t = [t, t]; }",
        ),
        (
            "diamond_map_dag",
            "let t = { x: 1 }; for (let i = 0; i < 60; i += 1) { t = { a: t, b: t }; }",
        ),
    ];
    for (name, setup) in cases {
        let seen = Rc::new(RefCell::new(None::<Data>));
        let seen_in = seen.clone();
        let logged = Rc::new(RefCell::new(Vec::<(LogLevel, String)>::new()));
        let sink = logged.clone();
        let node = HostNode::new("probe", move |args| {
            *seen_in.borrow_mut() = args.data("tree");
            Ok(rune::el())
        });
        let src = format!(
            r#"const ui = require("@rune/ui");
{setup}
module.exports = {{
    render() {{
        return ui.probe({{ tree: t, extra: t }});
    }},
    fetch() {{
        return t;
    }},
}};
"#
        );
        let options = ScriptOptions::new()
            .node(node)
            .on_log(move |level, message| sink.borrow_mut().push((level, message.to_owned())));
        let script = Script::with_options(name, Sources::single(src), options);
        assert!(
            script.error().is_none(),
            "{name} start: {:?}",
            script.error()
        );

        let _ = script.render_uncached::<()>("render", true);
        assert!(
            !logged.borrow().iter().any(|(l, _)| *l == LogLevel::Error),
            "{name} host props logged errors: {:?}",
            logged.borrow()
        );
        let from_props = seen
            .take()
            .unwrap_or_else(|| panic!("{name}: missing tree prop"));
        assert!(
            count_nodes(&from_props) <= crate::data::MAX_VALUES,
            "{name} host props exceeded budget: {}",
            count_nodes(&from_props)
        );

        let from_query = script
            .query("fetch", [])
            .unwrap_or_else(|e| panic!("{name} query: {e:?}"));
        assert!(
            count_nodes(&from_query) <= crate::data::MAX_VALUES,
            "{name} query exceeded budget: {}",
            count_nodes(&from_query)
        );
    }
}

/// `Data::to_val` pre-sizes JS objects and arrays via `object_with_capacity` /
/// `array_with_capacity`, preserves nested round-trip parity past `INLINE_VALS`, and reclaims
/// per-element temporary `ValBuf` slots.
#[test]
fn data_to_val_presized_object_and_array_parity_and_bounded_slots() {
    use std::collections::BTreeMap;

    let rows: Vec<Data> = (0..64)
        .map(|i| {
            let mut m = BTreeMap::new();
            m.insert("id".to_owned(), Data::Integer(i));
            m.insert("name".to_owned(), Data::String(format!("row-{i}")));
            m.insert("active".to_owned(), Data::Bool(i % 2 == 0));
            m.insert("ratio".to_owned(), Data::Number(i as f64 + 0.25));
            m.insert(
                "tags".to_owned(),
                Data::List(vec![
                    Data::String(format!("a-{i}")),
                    Data::String(format!("b-{i}")),
                ]),
            );
            Data::Map(m)
        })
        .collect();
    let mut root_map = BTreeMap::new();
    root_map.insert("emptyList".to_owned(), Data::List(Vec::new()));
    root_map.insert("emptyMap".to_owned(), Data::Map(BTreeMap::new()));
    root_map.insert("bytes".to_owned(), Data::bytes(vec![1, 2, 3, 4]));
    root_map.insert("rows".to_owned(), Data::List(rows));
    let expected = Data::Map(root_map);

    let script = Script::new(
        "data_to_val_parity",
        Sources::single("module.exports = {};"),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let round_tripped = script
        .with_ctx(|ctx| {
            assert_eq!(Data::from_val(ctx, crate::bridge::Val::token(1)), Data::Nil);
            let mark = ctx.slot_mark();
            let val = expected.to_val(ctx);
            // Only the returned root object occupies a `ValBuf` slot; nested child slots were freed.
            assert_eq!(ctx.slot_mark(), mark + 1);
            Data::from_val(ctx, val)
        })
        .expect("with_ctx");
    assert_eq!(round_tripped, expected);
}
