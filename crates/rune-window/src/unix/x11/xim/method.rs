//! Pure XIM locale-modifier candidate selection and reconnect predicates.

#![forbid(unsafe_code)]

/// One `XSetLocaleModifiers` candidate tried when opening an XIM server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModifierCandidate {
    pub(crate) modifier: String,
    pub(crate) is_fallback: bool,
}

fn push_unique(out: &mut Vec<ModifierCandidate>, modifier: &str, is_fallback: bool) {
    if !out.iter().any(|c| c.modifier == modifier) {
        out.push(ModifierCandidate { modifier: modifier.to_owned(), is_fallback });
    }
}

fn is_fallback_modifier(modifier: &str) -> bool {
    matches!(modifier, "" | "@im=local" | "@im=none")
}

/// Builds the ordered list of `XSetLocaleModifiers` candidates to attempt.
///
/// - When `XMODIFIERS` is set to a non-fallback value, tries it first as primary (adding the
///   `@im=fcitx` alias right after `@im=fcitx5`, because `fcitx5` registers `@server=fcitx`).
/// - When `XMODIFIERS` is explicitly `@im=local` or `@im=none`, treats it as a fallback without
///   overriding it from `GTK_IM_MODULE` / `QT_IM_MODULE`.
/// - When `XMODIFIERS` is unset or empty, derives primary XIM modifiers from `GTK_IM_MODULE`
///   and `QT_IM_MODULE` (`fcitx` / `fcitx5` -> `@im=fcitx`, `ibus` -> `@im=ibus`), then appends
///   the empty-string default before `@im=local` and `@im=none`.
pub(crate) fn candidate_modifiers(
    xmodifiers: Option<&str>,
    gtk_im: Option<&str>,
    qt_im: Option<&str>,
) -> Vec<ModifierCandidate> {
    let mut out = Vec::new();
    let xmod_trimmed = xmodifiers.map(str::trim).filter(|s| !s.is_empty());
    let xmod_tried = match xmod_trimmed {
        Some(xmod) if !is_fallback_modifier(xmod) => {
            push_unique(&mut out, xmod, false);
            if xmod == "@im=fcitx5" {
                push_unique(&mut out, "@im=fcitx", false);
            }
            true
        }
        Some(xmod) => {
            push_unique(&mut out, xmod, true);
            true
        }
        None => {
            for hint in [gtk_im, qt_im].into_iter().flatten() {
                match hint.trim() {
                    "fcitx" | "fcitx5" => push_unique(&mut out, "@im=fcitx", false),
                    "ibus" => push_unique(&mut out, "@im=ibus", false),
                    _ => {}
                }
            }
            false
        }
    };
    if !xmod_tried {
        push_unique(&mut out, "", true);
    }
    push_unique(&mut out, "@im=local", true);
    push_unique(&mut out, "@im=none", true);
    out
}

/// Builds XIM locale-modifier candidates from the current process environment.
pub(crate) fn env_candidates() -> Vec<ModifierCandidate> {
    let xmod = rune_core::env::var("XMODIFIERS");
    let gtk = rune_core::env::var("GTK_IM_MODULE");
    let qt = rune_core::env::var("QT_IM_MODULE");
    candidate_modifiers(xmod.as_deref(), gtk.as_deref(), qt.as_deref())
}

/// Returns the locale modifier to bind to `XRegisterIMInstantiateCallback` when watching for a
/// real XIM server to start or restart.
pub(crate) fn instantiate_modifier(candidates: &[ModifierCandidate]) -> Option<&str> {
    let first = candidates.iter().find(|c| !c.is_fallback)?;
    if first.modifier == "@im=fcitx5"
        && candidates.iter().any(|c| !c.is_fallback && c.modifier == "@im=fcitx")
    {
        Some("@im=fcitx")
    } else {
        Some(first.modifier.as_str())
    }
}

/// Returns whether an XIM instantiate callback should trigger a reconnect attempt.
#[inline]
pub(crate) const fn should_reconnect_on_instantiate(
    has_im: bool,
    is_destroyed: bool,
    is_fallback: bool,
) -> bool {
    !has_im || is_destroyed || is_fallback
}

/// Action for a `KeyPress`/`KeyRelease` drained from the dedicated XIM `Display*` after passing
/// it through `XFilterEvent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DrainedKeyAction {
    /// Consumed by Xlib (or a synthetic `KeyRelease` with `keycode == 0`).
    Ignore,
    /// Synthetic `KeyPress` (`keycode == 0`) signaling a pending `XIM_COMMIT` to read via
    /// `Xutf8LookupString`. X11 hardware keycodes are always `8..=255`, so `keycode == 0` is still
    /// looked up even when `XFilterEvent` returned `true` (for example, when `libX11 <= 1.8.7`'s
    /// single-bit `IS_FABRICATED` flag was cleared by an intervening key or collapsed across two
    /// fabricated events in one read).
    LookupCommit,
    /// Unfiltered non-zero key event replayed by the IM server (`XIM_FORWARD_EVENT`).
    Replay,
}

/// Classifies a drained XIM `KeyPress`/`KeyRelease` event (using the `keycode` captured before
/// `XFilterEvent`) after `XFilterEvent` has run.
#[inline]
pub(crate) const fn classify_drained_key(
    pressed: bool,
    keycode: u32,
    filtered: bool,
) -> DrainedKeyAction {
    if pressed && keycode == 0 {
        DrainedKeyAction::LookupCommit
    } else if !filtered && keycode != 0 {
        DrainedKeyAction::Replay
    } else {
        DrainedKeyAction::Ignore
    }
}

#[cfg(test)]
#[path = "method_tests.rs"]
mod tests;
