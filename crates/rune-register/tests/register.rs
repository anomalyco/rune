#![allow(unsafe_code)]

use rune_register::{collect, register, slice};

#[derive(Clone, Copy, Debug, PartialEq)]
struct Item(&'static str, u32);

slice!(SLICE: Item);
slice!(EMPTY_SLICE: Item);
slice!(VERY_LONG_DISTRIBUTED_SLICE_NAME_OVER_SIXTEEN_BYTES: Item);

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

#[cfg(target_family = "wasm")]
#[test]
fn wasm_lists_are_empty() {
    assert!(collect(&SLICE).is_empty());
    assert!(collect(&EMPTY_SLICE).is_empty());
    assert!(collect(&VERY_LONG_DISTRIBUTED_SLICE_NAME_OVER_SIXTEEN_BYTES).is_empty());
    assert!(collect(&alpha::SAME).is_empty());
    assert!(collect(&beta::SAME).is_empty());
}
