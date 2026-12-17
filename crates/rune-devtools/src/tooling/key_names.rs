//! Key names, modifiers and unmodified characters in headless scripts and `--keys`.
use crate::edit::Key;
use crate::input::key_table;

#[doc(hidden)] pub fn key_named(name: &str) -> Option<Key> {
    key_table::named_key_from_str(name).or_else(|| {
        // One character: stop after the second `char` instead of counting the whole name.
        let mut chars = name.chars();
        (chars.next().is_some() && chars.next().is_none()).then(|| Key::Text(name.to_owned()))
    })
}

/// Parses a script step's boolean modifier flags (`shift`, `ctrl`, `alt`, `logo`, `cmd`).
///
/// `"cmd": true` is the portable primary shortcut modifier (sets `Mods::cmd`, paired with
/// Command/`logo` on macOS/iOS and Control/`ctrl` on Linux and Windows). `"ctrl": true` sets
/// physical Control (`Mods::ctrl`, leaving `Mods::cmd` false): on non-Apple hosts it still
/// matches `mod+...` chords via `Chord::matches`, but it does not set `Mods::cmd` and will not
/// match `mod+...` chords on macOS/iOS.
#[doc(hidden)] pub fn script_mods(e: &rune_json::Value) -> crate::Mods {
    let flag = |k: &str| e[k].as_bool().unwrap_or(false);
    key_table::mods_from_script(flag("shift"), flag("ctrl"), flag("alt"), flag("logo"), flag("cmd"))
}

/// A script key's `Tx::key_base`: its `"base"`, else a one-character name typed without Shift
/// or Option (which change the character the key types), lowercased.
#[doc(hidden)] pub fn script_key_base(e: &rune_json::Value, name: &str, mods: crate::Mods) -> Option<char> {
    let one = |s: &str| { let mut c = s.chars(); c.next().filter(|_| c.next().is_none()) };
    match e["base"].as_str() {
        Some(base) => one(base),
        None => one(name).filter(|_| !mods.shift && !mods.alt).map(|c| c.to_ascii_lowercase()),
    }
}
