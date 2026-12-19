//! UAX #24 `Script_Extensions` lookup.

use crate::{Script, script};
use crate::tables::scripts::{SCRIPT_EXT_META, SCRIPT_EXT_OFF, SCRIPT_EXT_POOL};

/// Identity slice backing `script_extensions(ch)` when `ch` has no explicit
/// override in `ScriptExtensions.txt` (UAX #24 defines `scx(ch) = { sc(ch) }`).
pub(crate) static SINGLE_SCRIPT: [Script; Script::COUNT] = {
    let mut arr = [Script::Common; Script::COUNT];
    let mut i = 0usize;
    while i < Script::COUNT {
        arr[i] = Script::from_u8(i as u8);
        i += 1;
    }
    arr
};

#[inline]
fn find_extension_slice(cp: u32) -> Option<&'static [Script]> {
    let pos = SCRIPT_EXT_META.partition_point(|&m| (m & 0x001F_FFFF) <= cp);
    if pos == 0 {
        return None;
    }
    let idx = pos - 1;
    let meta = SCRIPT_EXT_META[idx];
    let lo = meta & 0x001F_FFFF;
    let len_m1 = (meta >> 21) & 0x3F;
    if cp > lo + len_m1 {
        return None;
    }
    let off = usize::from(SCRIPT_EXT_OFF[idx]);
    let count = ((meta >> 27) & 0x1F) as usize;
    Some(&SCRIPT_EXT_POOL[off..off + count])
}

/// Returns the sorted UAX #24 `Script_Extensions` set for `ch`.
///
/// Characters without an explicit `ScriptExtensions.txt` entry yield a
/// single-element slice containing `[script(ch)]`.
#[inline]
pub fn script_extensions(ch: char) -> &'static [Script] {
    if let Some(slice) = find_extension_slice(ch as u32) {
        return slice;
    }
    let s = script(ch) as usize;
    &SINGLE_SCRIPT[s..s + 1]
}

/// Returns `true` when `target` is in `ch`'s UAX #24 `Script_Extensions` set.
#[inline]
pub fn has_script_extension(ch: char, target: Script) -> bool {
    if let Some(slice) = find_extension_slice(ch as u32) {
        return slice.contains(&target);
    }
    script(ch) == target
}
