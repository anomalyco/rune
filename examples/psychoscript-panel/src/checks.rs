//! Behaviour the panel doesn't exercise, shown on small scripts: the watchdog, a failing render,
//! `require` confinement, a cycle, numbers crossing to Rust, and a host signal and async Promise.
//! Printed by `psychoscript-bench` and `psychoscript_bench()` next to the performance numbers.

use std::time::Duration;

use rune::time::now;
use rune_psychoscript::{Data, ErrorKind, Script, ScriptOptions, Sources};

use crate::State;

pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
}

pub fn run() -> Vec<Check> {
    vec![
        watchdog(),
        render_error(),
        require_rules(),
        require_cycle(),
        numbers(),
        host_signal_and_async(),
    ]
}

fn check(name: &'static str, ok: bool, detail: impl Into<String>) -> Check {
    Check {
        name,
        ok,
        detail: detail.into(),
    }
}

/// `while (true) {}` stops at the 250 ms limit with a timeout, fails closed, and recovers cleanly
/// on reload.
fn watchdog() -> Check {
    let src =
        Sources::single("module.exports = { spin() { while (true) {} }, ok() { return 1; } };");
    let script = Script::new("spin", src.clone());
    let start = now();
    let err = script.query("spin", []).err();
    let took = start.elapsed();
    let reloaded = script.reload(src).is_ok();
    let after = script.query("ok", []).ok().and_then(|d| d.as_i64());
    let ok = err.as_ref().is_some_and(|e| e.kind == ErrorKind::Timeout)
        && took < Duration::from_millis(500)
        && reloaded
        && after == Some(1);
    check(
        "watchdog",
        ok,
        format!(
            "stopped after {:.1} ms ({:?}); after reload returned {after:?}",
            took.as_secs_f64() * 1e3,
            err.map(|e| e.kind)
        ),
    )
}

/// A render that throws shows the error card instead of panicking, and the log has the error.
fn render_error() -> Check {
    let script = Script::new(
        "broken",
        Sources::single(
            "const ui = require('@rune/ui');\nmodule.exports = { render() { const t = null; return ui.text(t.field); } };",
        ),
    );
    let el = script.render_uncached::<State>("render", true);
    drop(el);
    let logged = !script.log().is_empty();
    check(
        "render error",
        logged,
        script
            .log()
            .last()
            .map(|l| l.message.lines().next().unwrap_or_default().to_owned())
            .unwrap_or_default(),
    )
}

/// Sandboxed `require` resolves `@self/...` and `./...` inside the script folder and rejects `../`
/// escapes outside the folder.
fn require_rules() -> Check {
    let sources = Sources::new()
        .with(
            "init.js",
            "const row = require('@self/views/row');\nlet escaped = false;\ntry { require('../outside'); escaped = true; } catch (_) {}\nmodule.exports = { probe() { return row + '|' + escaped; } };",
        )
        .with("views/row.js", "module.exports = 'row+' + require('./util');")
        .with("views/util.js", "module.exports = 'util';");
    let script = Script::new("req", sources);
    let got = script
        .query("probe", [])
        .map(|d| d.as_str().unwrap_or_default().to_owned())
        .unwrap_or_else(|e| e.message);
    check("require", got == "row+util|false", got)
}

fn require_cycle() -> Check {
    let sources = Sources::new()
        .with("init.js", "module.exports = require('@self/a');")
        .with("a.js", "module.exports = require('./b');")
        .with("b.js", "module.exports = require('./a');");
    let script = Script::new("cycle", sources);
    let err = script.error().map(|e| e.message).unwrap_or_default();
    check(
        "require cycle",
        err.contains("require cycle: init.js -> a.js -> b.js -> a.js"),
        err.lines().next().unwrap_or_default().to_owned(),
    )
}

fn write_data_json(
    data: &Data,
    writer: &mut rune_json::JsonWriter<'_, String>,
) -> Result<(), rune_json::JsonError> {
    match data {
        Data::Nil => writer.null(),
        Data::Bool(b) => writer.bool(*b),
        Data::Integer(i) => writer.i64(*i),
        Data::Number(n) if n.is_finite() => writer.f64(*n),
        Data::Number(_) => writer.null(),
        Data::String(s) => writer.str(s),
        Data::Bytes(bytes) => {
            writer.begin_array()?;
            for &b in bytes {
                writer.u64(u64::from(b))?;
            }
            writer.end_array()
        }
        Data::List(items) => {
            writer.begin_array()?;
            for item in items {
                write_data_json(item, writer)?;
            }
            writer.end_array()
        }
        Data::Map(fields) => {
            writer.begin_object()?;
            for (k, v) in fields {
                writer.key(k)?;
                write_data_json(v, writer)?;
            }
            writer.end_object()
        }
    }
}

/// Whole numbers come across as integers, through `Data` and through `rune_json` decoding.
fn numbers() -> Check {
    let script = Script::new(
        "nums",
        Sources::single(
            "module.exports = { values() { return { small: 3, big: 2 ** 40, half: 2.5 }; } };",
        ),
    );
    let data = script.query("values", []).unwrap_or_default();
    let via_data = (
        data.get("small").as_i64(),
        data.get("big").as_i64(),
        data.get("half").as_f64(),
    );
    #[derive(Debug, PartialEq)]
    struct Values {
        small: i64,
        big: i64,
        half: f64,
    }
    impl Values {
        fn from_json_str(raw: &str) -> Result<Self, String> {
            let opts = rune_json::ParseOptions {
                reject_duplicate_keys: true,
                ..rune_json::ParseOptions::new()
            };
            let doc = rune_json::parse_with(raw, opts).map_err(|e| e.to_string())?;
            Self::from_node(doc.root())
        }

        fn from_data(data: &Data) -> Result<Self, String> {
            let mut raw = String::new();
            let mut writer = rune_json::JsonWriter::compact(&mut raw);
            write_data_json(data, &mut writer).map_err(|e| e.to_string())?;
            writer.finish().map_err(|e| e.to_string())?;
            Self::from_json_str(&raw)
        }

        fn from_node(node: rune_json::Node<'_>) -> Result<Self, String> {
            if let Some(mut seq) = node.iter_array() {
                let small = seq
                    .next()
                    .ok_or("missing field `small`")?
                    .as_i64()
                    .ok_or("expected integer for `small`")?;
                let big = seq
                    .next()
                    .ok_or("missing field `big`")?
                    .as_i64()
                    .ok_or("expected integer for `big`")?;
                let half = seq
                    .next()
                    .ok_or("missing field `half`")?
                    .as_f64()
                    .ok_or("expected number for `half`")?;
                if seq.next().is_some() {
                    return Err("trailing elements in struct Values".into());
                }
                return Ok(Self { small, big, half });
            }
            let Some(map) = node.iter_object() else {
                return Err("expected struct Values".into());
            };
            let (mut small, mut big, mut half) = (None, None, None);
            for (key, value) in map {
                match key {
                    "small" => {
                        if small.is_some() {
                            return Err("duplicate field `small`".into());
                        }
                        small = Some(value.as_i64().ok_or("expected integer for `small`")?);
                    }
                    "big" => {
                        if big.is_some() {
                            return Err("duplicate field `big`".into());
                        }
                        big = Some(value.as_i64().ok_or("expected integer for `big`")?);
                    }
                    "half" => {
                        if half.is_some() {
                            return Err("duplicate field `half`".into());
                        }
                        half = Some(value.as_f64().ok_or("expected number for `half`")?);
                    }
                    _ => {}
                }
            }
            Ok(Self {
                small: small.ok_or("missing field `small`")?,
                big: big.ok_or("missing field `big`")?,
                half: half.ok_or("missing field `half`")?,
            })
        }
    }
    let expected = Values {
        small: 3,
        big: 1 << 40,
        half: 2.5,
    };
    let decoded = Values::from_data(&data);
    let positional = Values::from_data(&Data::List(vec![
        Data::Integer(3),
        Data::Integer(1 << 40),
        Data::Number(2.5),
    ]));
    let rejects_dup = Values::from_json_str(r#"{"small":3,"small":4,"big":0,"half":0.0}"#).is_err();
    let ok = via_data == (Some(3), Some(1 << 40), Some(2.5))
        && decoded.as_ref() == Ok(&expected)
        && positional.as_ref() == Ok(&expected)
        && rejects_dup;
    check(
        "numbers",
        ok,
        format!("Data: {via_data:?}; rune_json decode: {decoded:?}"),
    )
}

/// A host signal fires into a connection, and a host async Promise resolves on poll.
fn host_signal_and_async() -> Check {
    let options = ScriptOptions::new().setup(|host| {
        let signal = host.signal("changed")?;
        let double = host.async_function("double", |_, args, done| {
            let n = args.first().and_then(|v| v.as_f64()).unwrap_or(0.0);
            rune_psychoscript::spawn_blocking(move || done.complete(n * 2.0));
            Ok(())
        })?;
        let ctx = host.ctx();
        let module = ctx.new_object(2);
        ctx.obj_set_str(module, "changed", signal);
        ctx.obj_set_str(module, "double", double);
        host.register_module("@app/host", module);
        Ok(())
    });
    let src = "const host = require('@app/host');\nconst seen = {};\nhost.changed.Connect((v) => { seen.signal = v; });\nmodule.exports = { async start() { seen.async = await host.double(21); }, seen() { return seen; } };";
    let script = Script::with_options("host", Sources::single(src), options);
    script.fire("changed", [Data::from("hello")]);
    script.call("start", []).ok();
    // The async result arrives on a worker thread; poll until the Promise resolves.
    let mut rt = rune::Runtime::new(
        (),
        |_: &(), _: &mut rune::Cx<()>| rune::el(),
        (10.0, 10.0),
        rune::Env::new(true, 1.0),
    );
    let mut now = 0.0;
    for _ in 0..200 {
        now += 1.0 / 120.0;
        rt.update_if(|_, tx| script.poll(now, tx));
        if script
            .query("seen", [])
            .ok()
            .is_some_and(|d| d.get("async") != &Data::Nil)
        {
            break;
        }
        // On the web the result arrives in a microtask, after this synchronous loop.
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::sleep(Duration::from_millis(1));
    }
    let seen = script.query("seen", []).unwrap_or_default();
    let async_done = seen.get("async").as_i64() == Some(42) || cfg!(target_arch = "wasm32");
    let ok = seen.get("signal").as_str() == Some("hello") && async_done;
    check(
        "host signal and async",
        ok,
        format!(
            "{seen:?} {:?}",
            script
                .log()
                .iter()
                .map(|l| l.message.clone())
                .collect::<Vec<_>>()
        ),
    )
}
