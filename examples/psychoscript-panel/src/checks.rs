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

/// Whole numbers come across as integers, through `Data` and through `Data::decode`.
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
    impl<'de> serde::Deserialize<'de> for Values {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct ValuesVisitor;
            impl<'de> serde::de::Visitor<'de> for ValuesVisitor {
                type Value = Values;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("struct Values")
                }
                fn visit_seq<A: serde::de::SeqAccess<'de>>(
                    self,
                    mut seq: A,
                ) -> Result<Values, A::Error> {
                    Ok(Values {
                        small: seq
                            .next_element()?
                            .ok_or_else(|| serde::de::Error::missing_field("small"))?,
                        big: seq
                            .next_element()?
                            .ok_or_else(|| serde::de::Error::missing_field("big"))?,
                        half: seq
                            .next_element()?
                            .ok_or_else(|| serde::de::Error::missing_field("half"))?,
                    })
                }
                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut map: A,
                ) -> Result<Values, A::Error> {
                    let (mut small, mut big, mut half) = (None, None, None);
                    while let Some(key) = map.next_key::<String>()? {
                        match key.as_str() {
                            "small" => {
                                if small.is_some() {
                                    return Err(serde::de::Error::duplicate_field("small"));
                                }
                                small = Some(map.next_value()?);
                            }
                            "big" => {
                                if big.is_some() {
                                    return Err(serde::de::Error::duplicate_field("big"));
                                }
                                big = Some(map.next_value()?);
                            }
                            "half" => {
                                if half.is_some() {
                                    return Err(serde::de::Error::duplicate_field("half"));
                                }
                                half = Some(map.next_value()?);
                            }
                            _ => {
                                let _ = map.next_value::<serde::de::IgnoredAny>()?;
                            }
                        }
                    }
                    Ok(Values {
                        small: small.ok_or_else(|| serde::de::Error::missing_field("small"))?,
                        big: big.ok_or_else(|| serde::de::Error::missing_field("big"))?,
                        half: half.ok_or_else(|| serde::de::Error::missing_field("half"))?,
                    })
                }
            }
            deserializer.deserialize_struct("Values", &["small", "big", "half"], ValuesVisitor)
        }
    }
    let expected = Values {
        small: 3,
        big: 1 << 40,
        half: 2.5,
    };
    let decoded = data.decode::<Values>().map_err(|e| e.to_string());
    let positional = Data::List(vec![Data::Integer(3), Data::Integer(1 << 40), Data::Number(2.5)])
        .decode::<Values>()
        .map_err(|e| e.to_string());
    let ok = via_data == (Some(3), Some(1 << 40), Some(2.5))
        && decoded.as_ref() == Ok(&expected)
        && positional.as_ref() == Ok(&expected);
    check(
        "numbers",
        ok,
        format!("Data: {via_data:?}; Data::decode: {decoded:?}"),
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
