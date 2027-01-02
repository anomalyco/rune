#![no_main]

use libfuzzer_sys::fuzz_target;
use rune_markdown::{Options, Parser, root_table_rows};

fn run_markdown(text: &str, options: Options) {
    for (_event, range) in Parser::new_ext(text, options).into_offset_iter() {
        assert!(text.get(range).is_some(), "block event offset is not a valid UTF-8 slice");
    }
    for (_event, range) in Parser::new_inline(text, options).into_offset_iter() {
        assert!(text.get(range).is_some(), "inline event offset is not a valid UTF-8 slice");
    }
    for range in root_table_rows(text, options, 32) {
        assert!(text.get(range).is_some(), "table row offset is not a valid UTF-8 slice");
    }
}

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = core::str::from_utf8(data) {
        run_markdown(text, Options::all());
    }
    if let Some((prefix, rest)) = data.split_first_chunk::<4>()
        && let Ok(text) = core::str::from_utf8(rest)
    {
        let options = Options::from_bits_truncate(u32::from_le_bytes(*prefix));
        run_markdown(text, options);
    }
});
