//! The module's imports: whether the UTF-8 character at `ptr` (`len` bytes) may start or
//! continue an identifier, as JavaScript's `\p{ID_Start}` and `[\u200C\u200D\p{ID_Continue}]`
//! answer in Highlights' own host.

pub fn is_id_start(mem: &mut [u8], ptr: i32, len: i32) -> i32 {
    char_at(mem, ptr, len).is_some_and(rune_unicode::is_id_start) as i32
}

pub fn is_id_continue(mem: &mut [u8], ptr: i32, len: i32) -> i32 {
    char_at(mem, ptr, len)
        .is_some_and(|c| matches!(c, '\u{200c}' | '\u{200d}') || rune_unicode::is_id_continue(c))
        as i32
}

/// External fenced-language lookup hook used by `@pierre/highlights` when custom JS lexers are
/// registered; returns `0` when only the built-in lexers are active.
pub fn fence_language(_mem: &mut [u8], _ptr: i32, _len: i32) -> i32 {
    0
}

/// External fenced-block lexer hook; never called when `fence_language` returns `0`.
pub fn fence_lex(
    _mem: &mut [u8],
    _lang: i32,
    _from: i32,
    _to: i32,
    _reset: i32,
    _state: i32,
    _out: i32,
) -> i32 {
    0
}

/// External per-line live lexer hook for custom external modules; returns `0` for built-in lexers.
pub fn lex_line(
    _mem: &mut [u8],
    _ptr: i32,
    _len: i32,
    _reset: i32,
    _state: i32,
    _state_len: i32,
) -> i32 {
    0
}

fn char_at(mem: &[u8], ptr: i32, len: i32) -> Option<char> {
    let at = ptr as u32 as usize;
    let end = at.checked_add(len as u32 as usize)?;
    std::str::from_utf8(mem.get(at..end)?).ok()?.chars().next()
}
