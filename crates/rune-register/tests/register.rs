#![allow(unsafe_code)]

use rune_register::{Part, collect, register, slice};

#[derive(Clone, Copy, Debug, PartialEq)]
struct Item(&'static str, u32);

struct NonCopy(&'static str);

slice!(SLICE: Item);
slice!(EMPTY_SLICE: Item);
slice!(VERY_LONG_DISTRIBUTED_SLICE_NAME_OVER_SIXTEEN_BYTES: Item);
slice!(NON_COPY: NonCopy);
register!(NON_COPY: NonCopy = [NonCopy("nc")]);

#[cfg_attr(target_family = "wasm", allow(unused_imports))]
mod one {
    use super::{Item, SLICE, VERY_LONG_DISTRIBUTED_SLICE_NAME_OVER_SIXTEEN_BYTES, register};
    register!(SLICE: Item = [Item("z", 1), Item("y", 2),]);
    register!(SLICE: Item = []);
    register!(VERY_LONG_DISTRIBUTED_SLICE_NAME_OVER_SIXTEEN_BYTES: Item = [Item("long-1", 10)]);
}

#[cfg_attr(target_family = "wasm", allow(unused_imports))]
mod two {
    use super::{Item, SLICE, register};
    register!(SLICE: Item = [Item("w", 3)]);
}

mod alpha {
    use super::{Item, slice};
    slice!(pub(super) SAME: Item);
}

mod beta {
    use super::{Item, slice};
    slice!(pub(super) SAME: Item);
}

#[cfg_attr(target_family = "wasm", allow(unused_imports))]
mod split_reg {
    use super::alpha::SAME as ALPHA_ALIAS;
    use super::{Item, beta, register};
    register!(ALPHA_ALIAS: Item = [Item("alpha", 1)]);
    register!(beta::SAME: Item = [Item("beta", 2)]);
}

mod shadow {
    use super::{Item, register, slice};
    slice!(pub(super) ENTRY: Item);
    slice!(pub(super) SLOT: Item);
    slice!(pub(super) PART: Item);
    register!(ENTRY: Item = [Item("entry", 1)]);
    register!(SLOT: Item = [Item("slot", 2)]);
    register!(PART: Item = [Item("part", 3)]);
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn registered_parts_are_collected_in_module_order() {
    let names: Vec<_> = collect(&SLICE).iter().map(|i| i.0).collect();
    assert_eq!(names, ["z", "y", "w"]);
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn empty_long_and_same_named_slices_stay_isolated() {
    assert!(collect(&EMPTY_SLICE).is_empty());
    let long: Vec<_> = collect(&VERY_LONG_DISTRIBUTED_SLICE_NAME_OVER_SIXTEEN_BYTES)
        .iter()
        .map(|i| i.0)
        .collect();
    assert_eq!(long, ["long-1"]);
    assert_eq!(alpha::SAME.len(), 1);
    assert_eq!(beta::SAME.as_slice().len(), 1);
    let a: Vec<_> = collect(&alpha::SAME).iter().map(|i| i.0).collect();
    let b: Vec<_> = collect(&beta::SAME).iter().map(|i| i.0).collect();
    assert_eq!(a, ["alpha"]);
    assert_eq!(b, ["beta"]);
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn slice_is_copy_iterable_by_value_and_handles_shadowed_names() {
    fn assert_copy_clone<T: Copy + Clone>(value: T) -> T {
        value
    }

    let copied = assert_copy_clone(alpha::SAME);
    let static_parts: &'static [Part<Item>] = copied.static_slice();
    assert_eq!(static_parts.len(), 1);

    let mut by_val = Vec::new();
    for part in alpha::SAME {
        by_val.extend(part.items.iter().map(|i| i.0));
    }
    assert_eq!(by_val, ["alpha"]);

    let mut by_ref = Vec::new();
    for part in &beta::SAME {
        by_ref.extend(part.items.iter().map(|i| i.0));
    }
    assert_eq!(by_ref, ["beta"]);

    let non_copy = assert_copy_clone(NON_COPY);
    assert_eq!(non_copy.static_slice()[0].items[0].0, "nc");

    assert_eq!(
        collect(&shadow::ENTRY)
            .iter()
            .map(|i| i.0)
            .collect::<Vec<_>>(),
        ["entry"]
    );
    assert_eq!(
        collect(&shadow::SLOT)
            .iter()
            .map(|i| i.0)
            .collect::<Vec<_>>(),
        ["slot"]
    );
    assert_eq!(
        collect(&shadow::PART)
            .iter()
            .map(|i| i.0)
            .collect::<Vec<_>>(),
        ["part"]
    );
}

#[cfg(target_family = "wasm")]
#[test]
fn wasm_lists_are_empty() {
    let empty: &[Part<Item>] = &SLICE;
    assert!(collect(empty).is_empty());
    assert!(collect(&EMPTY_SLICE).is_empty());
    assert!(collect(&VERY_LONG_DISTRIBUTED_SLICE_NAME_OVER_SIXTEEN_BYTES).is_empty());
    assert!(collect(&alpha::SAME).is_empty());
    assert!(collect(&beta::SAME).is_empty());
    assert!(collect(&shadow::ENTRY).is_empty());
    assert!(collect(&shadow::SLOT).is_empty());
    assert!(collect(&shadow::PART).is_empty());
    assert!(NON_COPY.is_empty());
    assert!(
        NON_COPY
            .iter()
            .flat_map(|p| p.items)
            .all(|n| !n.0.is_empty())
    );
}
