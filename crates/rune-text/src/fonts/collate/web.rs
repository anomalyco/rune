//! Browser name collation via `Intl.Collator` (`collate/web.js`), carrying zero collation tables
//! in the wasm binary. Falls back to [`super::fallback`] if `Intl.Collator` is unavailable or
//! rejects the tag.

use std::cell::RefCell;
use std::cmp::Ordering;

use wasm_bindgen::prelude::*;

#[wasm_bindgen(module = "/src/fonts/collate/web.js")]
extern "C" {
    /// Compares `a` against `b` for `language` (BCP 47 tag, or `""` for the browser's default).
    /// Returns `-1` (`Less`), `0` (`Equal`), `1` (`Greater`), or `2` when unavailable.
    #[wasm_bindgen(js_name = compareNames)]
    fn js_compare_names(a: &str, b: &str, language: &str) -> i32;
}

thread_local! {
    static STATE: RefCell<(u64, Option<String>)> = const { RefCell::new((u64::MAX, None)) };
}

pub(super) fn collate(a: &str, b: &str) -> Ordering {
    STATE.with_borrow_mut(|(epoch, tag)| {
        let now = super::super::language::epoch();
        if *epoch != now {
            *epoch = now;
            *tag = super::super::language::chosen_tag();
        }
        let lang = tag.as_deref().unwrap_or("");
        match js_compare_names(a, b, lang) {
            -1 => Ordering::Less,
            0 => Ordering::Equal,
            1 => Ordering::Greater,
            _ => super::fallback::compare(a, b, tag.as_deref()),
        }
    })
}
