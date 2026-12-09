use super::*;

#[test]
fn a_fresh_module_keeps_nothing_above_its_first_page() {
    assert!(Wasm::new().mem[INPUT..].iter().all(|&b| b == 0));
}

#[test]
fn names_match_ignoring_ascii_case() {
    for (name, l) in Lang::aliases() {
        assert_eq!(
            Lang::from_name(&name.to_ascii_uppercase()),
            Some(l),
            "{name}"
        );
    }
    assert_eq!(Lang::from_name("TypeScript"), Lang::from_name("ts"));
    assert_eq!(Lang::from_name("C++"), Lang::from_name("cpp"));
    assert_eq!(Lang::from_name("TEXT"), Some(Lang::PLAIN));
    for name in ["", "rusty", "rus", "ruſt", "Rust "] {
        assert_eq!(Lang::from_name(name), None, "{name:?}");
    }
}
