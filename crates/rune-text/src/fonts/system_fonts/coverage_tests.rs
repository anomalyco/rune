use super::script_tags;

#[test]
fn script_tags_deduplicates_major_scripts_without_property_names_short() {
    let chars: Vec<char> = "A B ش अ 漢 あ ア 한 ก က ក ກ Я Ω א 123 !".chars().collect();
    assert_eq!(
        script_tags(&chars),
        vec![
            *b"Latn", *b"Arab", *b"Deva", *b"Hani", *b"Hira", *b"Kana", *b"Hang", *b"Thai",
            *b"Mymr", *b"Khmr", *b"Laoo", *b"Cyrl", *b"Grek", *b"Hebr",
        ],
    );
    assert!(script_tags(&[' ', '1', '!', '\u{0301}']).is_empty());
}