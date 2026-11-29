use super::{El, col, el, row, text};

#[test]
fn unkeyed_elements_return_none() {
    assert_eq!(el().key_ref(), None);
    assert_eq!(col().key_ref(), None);
    assert_eq!(row().key_ref(), None);
    assert_eq!(text("hello").key_ref(), None);
}

#[test]
fn key_builder_sets_key_ref() {
    let e = el().key("foo");
    assert_eq!(e.key_ref(), Some("foo"));

    let empty = el().key("");
    assert_eq!(empty.key_ref(), Some(""));
}

#[test]
fn key_can_be_overwritten_with_key_and_set_key() {
    let mut e = el().key("first");
    assert_eq!(e.key_ref(), Some("first"));

    e = e.key("second");
    assert_eq!(e.key_ref(), Some("second"));

    e.set_key("third");
    assert_eq!(e.key_ref(), Some("third"));
}

#[test]
fn helper_can_inspect_key_before_mount() {
    fn inspect(el: &El) -> Option<&str> {
        el.key_ref()
    }

    let plain = el();
    assert_eq!(inspect(&plain), None);

    let keyed = el().key(String::from("row-42"));
    assert_eq!(inspect(&keyed), Some("row-42"));
}
