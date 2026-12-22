//! Static default block keys (`"b0"`..`"b63"`) to avoid `format!` allocations in windowed `key_fn`.

use std::borrow::Cow;
use std::rc::Rc;

const BLOCK_KEYS: [&str; 64] = [
    "b0", "b1", "b2", "b3", "b4", "b5", "b6", "b7", "b8", "b9", "b10", "b11", "b12", "b13", "b14", "b15",
    "b16", "b17", "b18", "b19", "b20", "b21", "b22", "b23", "b24", "b25", "b26", "b27", "b28", "b29", "b30", "b31",
    "b32", "b33", "b34", "b35", "b36", "b37", "b38", "b39", "b40", "b41", "b42", "b43", "b44", "b45", "b46", "b47",
    "b48", "b49", "b50", "b51", "b52", "b53", "b54", "b55", "b56", "b57", "b58", "b59", "b60", "b61", "b62", "b63",
];

#[inline]
pub(in crate::markdown::render::blocks) fn default_block_key_cow(i: usize) -> Cow<'static, str> {
    BLOCK_KEYS.get(i).map_or_else(|| Cow::Owned(format!("b{i}")), |&s| Cow::Borrowed(s))
}

#[inline]
pub(super) fn default_block_key_rc(i: usize) -> Rc<str> {
    BLOCK_KEYS.get(i).map_or_else(|| Rc::from(format!("b{i}")), |&s| Rc::from(s))
}
