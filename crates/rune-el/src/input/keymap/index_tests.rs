use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune_core::fx::{FxHashMap, FxHasher};

use super::super::{KeyContext, KeyPredicate};
use super::{LINEAR_LIMIT, NameIndex, hash_name};
use crate::el::handlers::keymap::{ActionFn, KeymapElSpec};
use crate::{El, el};

fn fx_hash<T: Hash>(value: &T) -> u64 {
    let mut h = FxHasher::default();
    value.hash(&mut h);
    h.finish()
}

#[test]
fn small_lists_stay_unindexed_until_threshold() {
    let mut names = Vec::new();
    let mut index = NameIndex::new();
    for i in 0..LINEAR_LIMIT {
        names.push(format!("item.{i}"));
        index.pushed(names.len(), |j| &names[j]);
        assert!(index.0.is_none(), "unexpected allocation at len {}", names.len());
    }
    assert_eq!(index.find("item.0", names.len(), |j| &names[j]), Some(0));
    assert_eq!(index.find("missing", names.len(), |j| &names[j]), None);

    names.push(format!("item.{LINEAR_LIMIT}"));
    index.pushed(names.len(), |j| &names[j]);
    assert!(index.0.is_some(), "expected index above LINEAR_LIMIT");
    assert_eq!(index.find("item.0", names.len(), |j| &names[j]), Some(0));
    assert_eq!(
        index.find(&format!("item.{LINEAR_LIMIT}"), names.len(), |j| &names[j]),
        Some(LINEAR_LIMIT)
    );
    assert_eq!(index.find("missing", names.len(), |j| &names[j]), None);
}

#[test]
fn hash_collision_falls_back_to_tail_scan() {
    let names = ["alpha", "beta", "gamma", "delta"];
    let mut map = FxHashMap::default();
    // Point `gamma` and `missing` hashes at the earlier slot `0` (`alpha`) to simulate a collision.
    map.insert(hash_name("alpha"), 0);
    map.insert(hash_name("gamma"), 0);
    map.insert(hash_name("missing"), 0);
    let index = NameIndex(Some(Box::new(map)));

    assert_eq!(index.find("alpha", names.len(), |i| names[i]), Some(0));
    assert_eq!(index.find("gamma", names.len(), |i| names[i]), Some(2));
    assert_eq!(index.find("missing", names.len(), |i| names[i]), None);
    assert_eq!(index.find("unmapped", names.len(), |i| names[i]), None);
}

#[test]
fn large_key_context_values_preserve_order_override_and_shadowing() {
    let mut inner = KeyContext::new();
    for i in 0..120 {
        inner.insert_kv(format!("k{i}"), "inner");
    }
    inner.insert_kv("", "ignored").insert_kv("   ", "ignored");
    inner.insert_kv(" k4 ", "updated-early").insert_kv("k95", "updated-late");
    assert_eq!(inner.values().len(), 120);
    assert_eq!(inner.values()[4], ("k4".to_owned(), "updated-early".to_owned()));
    assert_eq!(inner.values()[95], ("k95".to_owned(), "updated-late".to_owned()));
    assert_eq!(inner.get("k4"), Some("updated-early"));
    assert_eq!(inner.get("k95"), Some("updated-late"));
    assert_eq!(inner.get("k60"), Some("inner"));
    assert_eq!(inner.get("absent"), None);
    assert!(inner.defines("k95"));
    assert!(!inner.defines("absent"));

    let mut outer = KeyContext::new();
    for i in 60..200 {
        outer.insert_kv(format!("k{i}"), "outer");
    }
    let resolved = KeyContext::resolve([&inner, &outer]);
    let keys: Vec<&str> = resolved.values().iter().map(|(k, _)| k.as_str()).collect();
    let expected: Vec<String> = (0..200).map(|i| format!("k{i}")).collect();
    assert_eq!(keys, expected.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(resolved.get("k4"), Some("updated-early"));
    assert_eq!(resolved.get("k95"), Some("updated-late"));
    assert_eq!(resolved.get("k119"), Some("inner"));
    assert_eq!(resolved.get("k120"), Some("outer"));
    assert_eq!(resolved.get("k199"), Some("outer"));

    // Inner layer with only a tag must still inherit outer's large value map cleanly.
    let tag_only = KeyContext::new().with_tag("Editor");
    let combined = KeyContext::resolve([&tag_only, &outer]);
    assert!(combined.has_tag("Editor"));
    assert_eq!(combined.values(), outer.values());
    assert_eq!(combined.get("k199"), Some("outer"));

    // `merge_from` into empty and non-empty contexts preserves later-wins semantics.
    let mut merged = KeyContext::new();
    merged.merge_from(&outer);
    assert_eq!(merged, outer);
    assert_eq!(fx_hash(&merged), fx_hash(&outer));
    merged.merge_from(&inner);
    assert_eq!(merged.get("k95"), Some("updated-late"));
    assert_eq!(merged.get("k150"), Some("outer"));
    assert_eq!(merged.get("k0"), Some("inner"));
}

#[test]
fn large_key_context_tags_unset_and_resolve_rebuilds_index() {
    let mut inner = KeyContext::new();
    for i in 0..80 {
        if i % 2 == 0 {
            inner.unset_tag(format!("t{i}"));
        } else {
            inner.insert_tag(format!("t{i}"));
        }
    }
    // Flip entries on both sides of LINEAR_LIMIT.
    inner.insert_tag(" t2 ");
    inner.unset_tag("t71");
    inner.insert_tag("   ");

    let mut outer = KeyContext::new();
    for i in 0..140 {
        outer.insert_tag(format!("t{i}"));
    }

    let resolved = KeyContext::resolve([&inner, &outer]);
    let mut direct = KeyContext::new();
    for i in 0..140 {
        let active = if i < 80 {
            (i % 2 == 1 || i == 2) && i != 71
        } else {
            true
        };
        let name = format!("t{i}");
        assert_eq!(resolved.has_tag(&name), active, "tag {name}");
        assert_eq!(resolved.defines(&name), active, "defines {name}");
        assert_eq!(resolved.matches(&KeyPredicate::new(&name)), active, "pred {name}");
        if active {
            direct.insert_tag(name);
        }
    }
    assert_eq!(resolved, direct);
    assert_eq!(fx_hash(&resolved), fx_hash(&direct));

    // Shrinking from > LINEAR_LIMIT down to <= LINEAR_LIMIT drops the index cleanly and stays
    // equal (and hash-equal) to a directly constructed small context.
    let mut mostly_unset = KeyContext::new();
    for i in 0..60 {
        mostly_unset.unset_tag(format!("u{i}"));
    }
    mostly_unset.insert_tag("keep_a").insert_tag("keep_b");
    let shrunk = KeyContext::resolve([&mostly_unset]);
    let small = KeyContext::new().with_tag("keep_a").with_tag("keep_b");
    assert_eq!(shrunk, small);
    assert_eq!(fx_hash(&shrunk), fx_hash(&small));
    assert!(shrunk.has_tag("keep_a") && shrunk.has_tag("keep_b"));
    assert!(!shrunk.has_tag("u0") && !shrunk.has_tag("u59"));
}

#[test]
fn large_action_spec_replaces_in_place_and_keeps_el_size() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<El>(), 160);

    let mut spec = KeymapElSpec::default();
    let initial: ActionFn = Rc::new(|_, _| false);
    for i in 0..150 {
        spec.set_action(format!("cmd.{i}"), initial.clone());
    }
    spec.set_action(String::new(), initial.clone());
    assert_eq!(spec.actions.len(), 150);

    let replacement: ActionFn = Rc::new(|_, _| true);
    for id in ["cmd.3", "cmd.31", "cmd.32", "cmd.140"] {
        spec.set_action(id.to_owned(), replacement.clone());
        assert!(Rc::ptr_eq(spec.handler_for(id).unwrap(), &replacement), "{id}");
    }
    assert_eq!(spec.actions.len(), 150);
    assert_eq!(spec.actions[3].id, "cmd.3");
    assert_eq!(spec.actions[140].id, "cmd.140");
    assert!(Rc::ptr_eq(spec.handler_for("cmd.50").unwrap(), &initial));
    assert!(spec.handler_for("cmd.missing").is_none());

    let cloned = spec.clone();
    assert!(spec.same(&cloned));
    assert!(spec.same_shape(&cloned));
    assert!(Rc::ptr_eq(cloned.handler_for("cmd.140").unwrap(), &replacement));

    // `El::with_key_context` works for both empty and pre-populated elements.
    let mut ctx = KeyContext::new();
    for i in 0..64 {
        ctx.insert_kv(format!("k{i}"), "v");
    }
    let moved = el().with_key_context(ctx.clone());
    assert_eq!(moved.handlers.keymap.as_ref().unwrap().context, ctx);
    let merged = el().key_context_kv("k0", "old").key_context("Base").with_key_context(ctx);
    let merged_ctx = &merged.handlers.keymap.as_ref().unwrap().context;
    assert!(merged_ctx.has_tag("Base"));
    assert_eq!(merged_ctx.get("k0"), Some("v"));
    assert_eq!(merged_ctx.get("k63"), Some("v"));
}

#[test]
fn large_n_actions_and_context_sanity() {
    const N: usize = 2_000;
    let mut spec = KeymapElSpec::default();
    let handler: ActionFn = Rc::new(|_, _| true);
    for i in 0..N {
        let id = format!("app.group.item_{i:04}");
        spec.set_action(id.clone(), handler.clone());
        spec.context.insert_tag(id.clone());
        spec.context.insert_kv(id, "on");
    }
    let resolved = KeyContext::resolve([&spec.context]);
    assert_eq!(spec.actions.len(), N);
    assert_eq!(resolved.values().len(), N);
    assert!(spec.handler_for("app.group.item_1999").is_some());
    assert!(resolved.has_tag("app.group.item_1999"));
    assert_eq!(resolved.get("app.group.item_1999"), Some("on"));
    assert!(resolved.matches(&KeyPredicate::new("app.group.item_1999 == on")));
}
