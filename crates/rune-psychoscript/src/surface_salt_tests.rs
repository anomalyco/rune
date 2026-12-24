//! `Script::surface_with_salt` and `Script::view_with_salt`: host-state memo invalidation for
//! native `HostNode`s (such as `TextEdit` during IME preedit and caret movement) without flushing
//! inner `view.Memo`, sibling surfaces, or frozen `HostTemplates`.

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune::edit::Clause;
use rune::{Cx, Env, Ime, Key, KeyEvent, Mods, Runtime, TextEdit, TextStyle, col, text_input};

use crate::{HostNode, Script, ScriptOptions, Sources};

fn hash_edit(edit: &TextEdit) -> u64 {
    let mut h = rune_core::fx::FxHasher::default();
    edit.hash(&mut h);
    h.finish()
}

fn find_el<'a>(elements: &'a [rune::ElementInfo], key: &str) -> &'a rune::ElementInfo {
    elements
        .iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key}"))
}

fn host_template_stats(script: &Script) -> (usize, u64, u64) {
    script
        .inner
        .vm()
        .expect("live vm")
        .templates
        .borrow()
        .host
        .stats()
}

/// `Script::surface_with_salt` invalidates the target surface when a Rust-owned `TextEdit`
/// mutates via `on_edit` during IME preedit and arrow-key caret movement (without invoking JS),
/// while steady frames stay memoized at 0 VM calls and sibling `view.Memo`, other surfaces, and
/// frozen `HostTemplates` stay cached.
#[test]
fn surface_with_salt_tracks_host_text_edit_ime_preedit_and_caret_without_flushing_memos() {
    struct Host {
        script: Script,
        edit: TextEdit,
        snapshot: Rc<RefCell<TextEdit>>,
        other_tick: u64,
        use_salt: bool,
    }

    let snapshot = Rc::new(RefCell::new(TextEdit::new("ab")));
    let snapshot_in = Rc::clone(&snapshot);

    let editor_node = HostNode::new("nativeEditor", move |_args| {
        let edit = snapshot_in.borrow();
        Ok(text_input(&edit, TextStyle::new(14.0, 400.0))
            .key("editor")
            .label("Editor")
            .size(240.0, 32.0)
            .on_edit(|s: &mut Host| &mut s.edit))
    });

    let src = r#"
const ui = require("@rune/ui");
const EDITOR_STYLE = Object.freeze({ w: 240, h: 32 });
let mainBuilds = 0;
let sidebarBuilds = 0;
let toolbarBuilds = 0;
module.exports = {
    main(view) {
        mainBuilds += 1;
        return ui.col({ w: 300, h: 120, gap: 4 }, [
            ui.nativeEditor(EDITOR_STYLE),
            view.Memo("sidebar", 1, () => {
                sidebarBuilds += 1;
                return ui.text("sidebar", { key: "sidebar" });
            }),
        ]);
    },
    toolbar() {
        toolbarBuilds += 1;
        return ui.text("toolbar", { key: "toolbar" });
    },
    stats() {
        return { mainBuilds, sidebarBuilds, toolbarBuilds };
    },
};
"#;

    let script = Script::with_options(
        "surface_salt_ime",
        Sources::single(src),
        ScriptOptions::new().node(editor_node),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let view = |s: &Host, cx: &mut Cx<Host>| {
        *s.snapshot.borrow_mut() = s.edit.clone();
        let main = if s.use_salt {
            s.script.surface_with_salt(cx, "main", hash_edit(&s.edit))
        } else {
            s.script.surface(cx, "main")
        };
        let toolbar = s.script.surface(cx, "toolbar");
        col().w_full().h_full().child(main).child(toolbar)
    };

    let mut rt = Runtime::new(
        Host {
            script,
            edit: TextEdit::new("ab"),
            snapshot,
            other_tick: 0,
            use_salt: true,
        },
        view,
        (320.0, 180.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Focus the Rust-owned TextEdit via pointer click (no JS callbacks invoked).
    let (ex, ey) = rt.find("editor").expect("editor laid out");
    rt.pointer_down(ex, ey);
    rt.pointer_up(ex, ey);
    rt.frame(0.016);
    assert!(rt.state.edit.focused, "editor must be focused");

    // Steady commit with unrelated host state change: extra_salt is unchanged -> 0 VM calls.
    let calls_before = rt.state.script.metrics().vm_calls;
    let renders_before = rt.state.script.metrics().renders;
    rt.update(|s, _| s.other_tick += 1);
    rt.frame(0.016);
    assert_eq!(
        rt.state.script.metrics().vm_calls,
        calls_before,
        "steady frame with unchanged salt must not enter the VM"
    );
    assert_eq!(
        rt.state.script.metrics().renders,
        renders_before,
        "steady frame with unchanged salt must hit surface memo"
    );

    // 1. IME preedit mutates TextEdit directly via on_edit without advancing script.version().
    let version_before = rt.state.script.version();
    let (tpl_len0, tpl_hits0, tpl_misses0) = host_template_stats(&rt.state.script);
    assert_eq!(tpl_len0, 1, "frozen HostNode style cached");
    assert_eq!(tpl_misses0, 1, "initial frozen HostNode decode missed once");

    rt.ime(Ime::Preedit(
        "nihao".into(),
        Some((0, 5)),
        vec![Clause::new(0..5).target()],
    ));
    rt.frame(0.016);

    assert_eq!(
        rt.state.script.version(),
        version_before,
        "IME preedit must not require entering JS VM via event/signal"
    );
    let els = rt.elements();
    let editor = find_el(&els, "editor");
    assert_eq!(
        editor.text.as_deref(),
        Some("abnihao"),
        "surface_with_salt must render live IME preedit text"
    );
    assert_eq!(
        editor.preedit_range,
        Some([2, 7]),
        "surface_with_salt must expose active IME preedit underline range"
    );

    // 2. IME commit replaces preedit with committed text and clears preedit_range.
    rt.ime(Ime::Commit("你好".into()));
    rt.frame(0.016);
    let els = rt.elements();
    let editor = find_el(&els, "editor");
    assert_eq!(editor.text.as_deref(), Some("ab你好"));
    assert_eq!(editor.preedit_range, None);
    let caret_end = editor.caret.expect("caret visible after commit");

    // 3. Arrow-key caret movement mutates TextEdit without JS and moves the rendered caret.
    rt.key(KeyEvent {
        key: Key::Left,
        mods: Mods::default(),
    });
    rt.frame(0.016);
    let els = rt.elements();
    let editor = find_el(&els, "editor");
    let caret_left = editor.caret.expect("caret visible after Left arrow");
    assert!(
        caret_left[0] < caret_end[0],
        "caret x must move left after ArrowLeft: end={caret_end:?}, left={caret_left:?}"
    );

    // Inner view.Memo, sibling surface, and frozen HostTemplates stayed cached throughout.
    let (tpl_len1, tpl_hits1, tpl_misses1) = host_template_stats(&rt.state.script);
    assert_eq!(
        tpl_len1, 1,
        "surface_with_salt must not flush frozen HostTemplates"
    );
    assert_eq!(
        tpl_misses1, tpl_misses0,
        "surface_with_salt must not cause new HostTemplates misses"
    );
    assert!(
        tpl_hits1 > tpl_hits0,
        "rebuilds must hit cached HostTemplates: before={tpl_hits0}, after={tpl_hits1}"
    );
    let stats = rt.state.script.query("stats", []).expect("stats");
    assert_eq!(
        stats.get("sidebarBuilds").as_i64(),
        Some(1),
        "inner view.Memo must stay cached across surface_with_salt invalidations"
    );
    assert_eq!(
        stats.get("toolbarBuilds").as_i64(),
        Some(1),
        "sibling surface must stay cached across surface_with_salt invalidations"
    );
    assert!(
        stats.get("mainBuilds").as_i64().unwrap_or(0) >= 4,
        "main surface rebuilt for focus, preedit, commit, and caret move"
    );

    // Default Script::surface (without salt) still keeps its memoized-on-script-version contract.
    rt.update(|s, _| s.use_salt = false);
    rt.frame(0.016);
    let renders_unsalted = rt.state.script.metrics().renders;
    rt.ime(Ime::Preedit("wu".into(), Some((0, 2)), Vec::new()));
    rt.frame(0.016);
    assert_eq!(
        rt.state.script.metrics().renders,
        renders_unsalted,
        "plain Script::surface remains memoized strictly on script version/salt"
    );
}

/// `Script::view_with_salt` delegates to `"render"`, honors `with_event_tag` isolation, and still
/// invalidates when dark appearance or `set_reduced_motion` changes with a constant `extra_salt`.
#[test]
fn view_with_salt_respects_extra_salt_event_tags_dark_and_reduced_motion() {
    struct Host {
        script: Script,
        salt_a: u64,
        salt_b: u64,
        routed: Rc<RefCell<Vec<u64>>>,
    }

    let routed = Rc::new(RefCell::new(Vec::new()));
    let routed_in = Rc::clone(&routed);

    let src = r#"
const ui = require("@rune/ui");
let builds = 0;
module.exports = {
    render(view) {
        builds += 1;
        return ui.col({ w: 120, h: 40 }, [
            ui.row(
                {
                    key: "btn",
                    w: 80,
                    h: 30,
                    onPress() {},
                },
                [ui.text(`${view.dark ? "dark" : "light"}:${view.reducedMotion ? "rm" : "full"}:${builds}`, { key: "lbl" })],
            ),
        ]);
    },
    builds() {
        return builds;
    },
};
"#;

    let script = Script::with_options(
        "view_salt",
        Sources::single(src),
        ScriptOptions::new().event_router(move |tag, ev, tx| {
            routed_in.borrow_mut().push(tag);
            ev.run(tx)
        }),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let view = |s: &Host, cx: &mut Cx<Host>| {
        let a = s
            .script
            .with_event_tag(10, || s.script.view_with_salt(cx, s.salt_a));
        let b = s
            .script
            .with_event_tag(20, || s.script.view_with_salt(cx, s.salt_b));
        col().w_full().h_full().child(a).child(b)
    };

    let mut rt = Runtime::new(
        Host {
            script,
            salt_a: 1,
            salt_b: 1,
            routed: Rc::clone(&routed),
        },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.script.metrics().renders, 2, "initial build for both tags");

    // Steady frame: 0 renders.
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(rt.state.script.metrics().renders, 2);

    // Changing salt_a rebuilds only tag 10's surface, leaving tag 20 cached.
    rt.update(|s, _| s.salt_a = 2);
    rt.frame(0.016);
    assert_eq!(rt.state.script.metrics().renders, 3);

    // Clicking tag 10's button routes to tag 10, not tag 20.
    let btn10 = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("btn") && e.path.contains("@10/"))
        .expect("tag 10 button laid out");
    let (x, y) = (btn10.rect[0] + btn10.rect[2] * 0.5, btn10.rect[1] + btn10.rect[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.016);
    assert_eq!(*rt.state.routed.borrow(), vec![10]);

    // Theme flip and reduced-motion toggle still invalidate even when extra_salt is constant.
    let renders_before_theme = rt.state.script.metrics().renders;
    rt.set_system_dark(false);
    rt.frame(0.016);
    assert_eq!(
        rt.state.script.metrics().renders,
        renders_before_theme + 2,
        "dark flip invalidates both tagged view_with_salt surfaces"
    );
    let els = rt.elements();
    assert!(
        els.iter()
            .any(|e| e.text.as_deref().is_some_and(|t| t.starts_with("light:full:"))),
        "rendered text reflects light mode"
    );

    let renders_before_rm = rt.state.script.metrics().renders;
    rt.update(|s, _| s.script.set_reduced_motion(true));
    rt.frame(0.016);
    assert_eq!(
        rt.state.script.metrics().renders,
        renders_before_rm + 2,
        "set_reduced_motion invalidates both tagged view_with_salt surfaces"
    );
    let els = rt.elements();
    assert!(
        els.iter()
            .any(|e| e.text.as_deref().is_some_and(|t| t.starts_with("light:rm:"))),
        "rendered text reflects reduced motion"
    );
}
