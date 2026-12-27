//! Tests for pre-swap dry-render validation, `last_reload_error`, `on_reload_error`, and
//! `reload_cold`.

use std::cell::RefCell;
use std::rc::Rc;

use crate::{Data, ErrorKind, Script, ScriptError, ScriptOptions, Sources};

#[test]
fn dry_render_failure_keeps_old_vm_alive_and_records_last_reload_error() {
    let seen: Rc<RefCell<Vec<ScriptError>>> = Rc::default();
    let seen_cb = Rc::clone(&seen);
    let opts = ScriptOptions::new()
        .strict_props(true)
        .dry_render_surfaces(&["render"])
        .on_reload_error(move |err| seen_cb.borrow_mut().push(err.clone()));

    let good_v1 = r#"
const ui = require("@rune/ui");
module.exports = {
    version() { return 1; },
    render() { return ui.text("ok v1"); },
};
"#;
    let script = Script::with_options("dry-render", Sources::single(good_v1), opts);
    assert!(script.error().is_none());
    assert!(script.last_reload_error().is_none());
    assert_eq!(script.query("version", []).unwrap(), Data::from(1));

    // Candidate initializes cleanly, then throws during render().
    let bad_render = r#"
module.exports = {
    version() { return 2; },
    render() { throw new TypeError("boom in render"); },
};
"#;
    let err = script.reload(Sources::single(bad_render)).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Runtime);
    assert!(err.message.contains("boom in render"), "{err}");
    assert_eq!(script.last_reload_error().as_ref(), Some(&err));
    assert!(script.error().is_none(), "live VM must remain healthy");
    assert_eq!(script.query("version", []).unwrap(), Data::from(1));
    assert_eq!(seen.borrow().len(), 1);

    // Candidate violates strict_props during render().
    let bad_prop = r#"
const ui = require("@rune/ui");
module.exports = {
    version() { return 3; },
    render() { return ui.col({ noSuchProp: 1 }, []); },
};
"#;
    assert!(script.reload(Sources::single(bad_prop)).is_err());
    assert_eq!(script.query("version", []).unwrap(), Data::from(1));
    assert_eq!(seen.borrow().len(), 2);

    // Compile error also records last_reload_error while keeping v1 live.
    let syntax_err = script.reload(Sources::single("function (")).unwrap_err();
    assert_eq!(syntax_err.kind, ErrorKind::Syntax);
    assert_eq!(script.last_reload_error().as_ref(), Some(&syntax_err));
    assert_eq!(script.query("version", []).unwrap(), Data::from(1));

    // A healthy reload swaps in v4 and clears last_reload_error.
    let good_v4 = r#"
const ui = require("@rune/ui");
module.exports = {
    version() { return 4; },
    render() { return ui.text("ok v4"); },
};
"#;
    script.reload(Sources::single(good_v4)).expect("good reload");
    assert!(script.last_reload_error().is_none());
    assert_eq!(script.query("version", []).unwrap(), Data::from(4));
}

#[test]
fn reload_cold_skips_hot_state_transfer() {
    let v1 = r#"
module.exports = {
    saveHotState() { return "legacy-shape"; },
    value() { return 1; },
};
"#;
    let v2 = r#"
let loaded = 0;
module.exports = {
    loadHotState(s) {
        if (typeof s !== "number") throw new Error("incompatible hot state");
        loaded = s;
    },
    value() { return loaded + 10; },
};
"#;
    let script = Script::new("reload-cold", Sources::single(v1));
    assert!(script.reload(Sources::single(v2)).is_err());
    assert!(script.last_reload_error().is_some());
    assert_eq!(script.query("value", []).unwrap(), Data::from(1));

    script.reload_cold(Sources::single(v2)).expect("cold reload");
    assert!(script.last_reload_error().is_none());
    assert_eq!(script.query("value", []).unwrap(), Data::from(10));
}
