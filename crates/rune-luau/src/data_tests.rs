//! Conversion tests for `Data` across `FromLua` (`from_value`), `from_stack`, and `IntoLua`.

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

/// Legitimate wide tables convert intact through both `from_value` (`Script::query`) and
/// `read_stack` (host node props), preserving types and round-tripping through `IntoLua`.
#[test]
fn wide_legitimate_tables_convert_intact_across_from_value_and_read_stack() {
    let seen = Rc::new(RefCell::new(None::<Data>));
    let seen_in = seen.clone();
    let logged = Rc::new(RefCell::new(Vec::<(LogLevel, String)>::new()));
    let sink = logged.clone();
    let node = HostNode::new("probe", move |args| {
        *seen_in.borrow_mut() = args.data("payload");
        Ok(rune::el())
    });
    let src = r#"
local ui = require("@rune/ui")
local rows = {}
for i = 1, 500 do
    rows[i] = { id = i, label = "item-" .. i, active = (i % 2 == 0), ratio = i + 0.5 }
end
return {
    render = function()
        return ui.probe({ payload = rows })
    end,
    fetch = function()
        return rows
    end,
    echo = function(v)
        return v
    end,
}
"#;
    let options = ScriptOptions::new()
        .node(node)
        .on_log(move |level, message| sink.borrow_mut().push((level, message.to_owned())));
    let script = Script::with_options("data_wide", Sources::single(src), options);
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let _ = script.render_uncached::<()>("render", true);
    assert!(logged.borrow().is_empty(), "unexpected logs: {:?}", logged.borrow());
    let from_props = seen.take().expect("props payload");
    let from_query = script.query("fetch", []).expect("query payload");
    assert_eq!(from_props, from_query, "from_stack and from_value must agree on wide tables");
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

    let echoed = script.query("echo", [from_query.clone()]).expect("roundtrip");
    assert_eq!(echoed, from_query);
}

/// Multi-branch cyclic tables (`t[1] = t; t[2] = t` and `t.a = t; t.b = t`), shared exponential
/// DAGs, and huge tables of non-string keys stop cleanly at `MAX_VALUES` in both `from_value`
/// (`Script::query`) and `read_stack` (host node props) instead of taking O(2^64) time.
#[test]
fn cyclic_and_dag_tables_stop_at_node_budget_in_from_value_and_read_stack() {
    let cases = [
        ("cyclic_list", "local t = {}
t[1] = t
t[2] = t"),
        ("cyclic_map", "local t = {}
t.a = t
t.b = t"),
        ("diamond_dag", "local t = { 1 }
for _ = 1, 60 do t = { t, t } end"),
        ("table_keys", "local t = {}
for i = 1, 100000 do t[{}] = i end"),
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
            r#"local ui = require("@rune/ui")
{setup}
return {{
    render = function()
        return ui.probe({{ tree = t, extra = t }})
    end,
    fetch = function()
        return t
    end,
}}
"#
        );
        let options = ScriptOptions::new()
            .node(node)
            .on_log(move |level, message| sink.borrow_mut().push((level, message.to_owned())));
        let script = Script::with_options(name, Sources::single(src), options);
        assert!(script.error().is_none(), "{name} start: {:?}", script.error());

        // read_stack path (via host node props, sharing budget across both `tree` and `extra`).
        let _ = script.render_uncached::<()>("render", true);
        assert!(
            !logged.borrow().iter().any(|(l, _)| *l == LogLevel::Error),
            "{name} read_stack logged errors: {:?}",
            logged.borrow()
        );
        let from_props = seen.take().unwrap_or_else(|| panic!("{name}: missing tree prop"));
        assert!(
            count_nodes(&from_props) <= crate::data::MAX_VALUES,
            "{name} read_stack exceeded budget: {}",
            count_nodes(&from_props)
        );

        // from_value path (via Data::from_lua in Script::query).
        let from_query = script.query("fetch", []).unwrap_or_else(|e| panic!("{name} query: {e:?}"));
        assert!(
            count_nodes(&from_query) <= crate::data::MAX_VALUES,
            "{name} from_value exceeded budget: {}",
            count_nodes(&from_query)
        );
    }
}
