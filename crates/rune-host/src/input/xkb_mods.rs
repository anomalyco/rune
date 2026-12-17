//! Pure resolution of Linux XKB virtual modifier mappings (`Alt`, `Super`, `Hyper`, `Meta`,
//! `LevelThree`, `ScrollLock`).
//!
//! XKB carries only eight real modifier bits (`Shift`, `Lock`, `Control`, `Mod1`–`Mod5`) over the
//! wire, while layouts bind virtual modifiers (`Super`, `Hyper`, `Meta`, `Alt`, `LevelThree`,
//! `ScrollLock`) onto those bits. Resolving the keymap's real-bit masks into disjoint buckets
//! ensures:
//! - `caps:hyper` / modern `xkeyboard-config` (`Super` on `Mod4`, `Hyper` on `Mod3`) reports
//!   `Hyper` without setting `Mods::logo`;
//! - `altwin:hyper_win` / `altwin:meta_win` (`Super` unmapped, `Hyper` or `Meta` on `Mod4`)
//!   reports `Hyper` or `Meta` without falsely setting `Mods::logo`;
//! - legacy layouts that alias `Hyper` onto `Super`'s `Mod4` or `Meta` onto `Alt`'s `Mod1` keep
//!   `Super` and `Alt` working without fabricating false `Hyper` or `Meta` flags;
//! - minimal keymaps without virtual modifier declarations fall back to `Mod1` for `Alt`, `Mod4`
//!   for `Super`, and `Mod5` for `AltGraph` (`LevelThree`);
//! - probing forward (depressing each virtual modifier's own bit and reading back the effective
//!   real-modifier mask) works on every `libxkbcommon` version, including `< 1.8` where
//!   `xkb_state_mod_index_is_active` and `xkb_state_mod_name_is_active` always report `0` for
//!   virtual modifiers.

/// Raw real-modifier bitmasks (bits `0..8`) probed once from an XKB keymap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct RawModMasks {
    /// Virtual `"Alt"` real-modifier bitmask (`None` if undeclared, `Some(0)` if unmapped).
    pub alt: Option<u32>,
    /// Virtual `"Super"` real-modifier bitmask (`None` if undeclared, `Some(0)` if unmapped).
    pub super_mod: Option<u32>,
    /// Virtual `"Hyper"` real-modifier bitmask (`None` if undeclared, `Some(0)` if unmapped).
    pub hyper: Option<u32>,
    /// Virtual `"Meta"` real-modifier bitmask (`None` if undeclared, `Some(0)` if unmapped).
    pub meta: Option<u32>,
    /// Virtual `"LevelThree"` real-modifier bitmask (`None` if undeclared, `Some(0)` if unmapped).
    pub level_three: Option<u32>,
    /// Virtual `"ScrollLock"` real-modifier bitmask (`None` if undeclared, `Some(0)` if unmapped).
    pub scroll_lock: Option<u32>,
    /// Real `"Mod1"` bitmask (typically `1 << 3`), used only as a fallback when `"Alt"` is undeclared.
    pub mod1: u32,
    /// Real `"Mod4"` bitmask (typically `1 << 6`), used only as a fallback when `"Super"` is undeclared.
    pub mod4: u32,
    /// Real `"Mod5"` bitmask (typically `1 << 7`), used only as a fallback when `"LevelThree"` is undeclared.
    pub mod5: u32,
}

/// Resolved, disjoint real-modifier bitmasks for evaluating `xkb_state_serialize_mods(EFFECTIVE)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ResolvedModMasks {
    pub alt: u32,
    pub super_mod: u32,
    pub hyper: u32,
    pub meta: u32,
    pub alt_graph: u32,
    pub scroll_lock: u32,
}

impl ResolvedModMasks {
    /// Standard fallback when no keymap is available yet: `Alt = Mod1`, `Super = Mod4`,
    /// `AltGraph = Mod5`.
    #[doc(hidden)] pub const fn fallback() -> Self {
        Self {
            alt: 1 << 3,
            super_mod: 1 << 6,
            hyper: 0,
            meta: 0,
            alt_graph: 1 << 7,
            scroll_lock: 0,
        }
    }

    #[inline]
    #[doc(hidden)] pub const fn alt_active(self, effective: u32) -> bool {
        self.alt != 0 && (effective & self.alt) == self.alt
    }

    #[inline]
    #[doc(hidden)] pub const fn super_active(self, effective: u32) -> bool {
        self.super_mod != 0 && (effective & self.super_mod) == self.super_mod
    }

    #[inline]
    #[doc(hidden)] pub const fn hyper_active(self, effective: u32) -> bool {
        self.hyper != 0 && (effective & self.hyper) == self.hyper
    }

    #[inline]
    #[doc(hidden)] pub const fn meta_active(self, effective: u32) -> bool {
        self.meta != 0 && (effective & self.meta) == self.meta
    }

    #[inline]
    #[doc(hidden)] pub const fn alt_graph_active(self, effective: u32) -> bool {
        self.alt_graph != 0 && (effective & self.alt_graph) == self.alt_graph
    }

    #[inline]
    #[doc(hidden)] pub const fn scroll_lock_active(self, effective: u32) -> bool {
        self.scroll_lock != 0 && (effective & self.scroll_lock) == self.scroll_lock
    }
}

/// Resolves raw XKB virtual-modifier bitmasks into disjoint effective bitmasks.
#[doc(hidden)] pub const fn resolve_mod_masks(raw: RawModMasks) -> ResolvedModMasks {
    let alt = match raw.alt {
        Some(m) => m,
        None => {
            if raw.mod1 != 0 && matches!(raw.meta, Some(m) if m == raw.mod1) {
                0
            } else {
                raw.mod1
            }
        }
    };
    let super_mod = match raw.super_mod {
        Some(m) => m,
        None => {
            if raw.mod4 != 0
                && (matches!(raw.hyper, Some(m) if m == raw.mod4)
                    || matches!(raw.meta, Some(m) if m == raw.mod4))
            {
                0
            } else {
                raw.mod4
            }
        }
    };
    let hyper = match raw.hyper {
        Some(m) => m & !super_mod & !alt,
        None => 0,
    };
    let meta = match raw.meta {
        Some(m) => m & !alt & !super_mod & !hyper,
        None => 0,
    };
    let alt_graph = match raw.level_three {
        Some(m) => m,
        None => {
            if raw.mod5 != 0
                && (matches!(raw.hyper, Some(m) if m == raw.mod5)
                    || matches!(raw.meta, Some(m) if m == raw.mod5))
            {
                0
            } else {
                raw.mod5
            }
        }
    };
    let scroll_lock = match raw.scroll_lock {
        Some(m) => m,
        None => 0,
    };
    ResolvedModMasks { alt, super_mod, hyper, meta, alt_graph, scroll_lock }
}

/// Probes a virtual modifier's real-modifier bitmask (bits `0..8`) by depressing its own bit
/// (`1 << index`) on a scratch XKB state and reading back the effective mask.
///
/// Probing forward works on every `libxkbcommon` version: before `1.8`,
/// `xkb_state_mod_index_is_active` only tests whether `1 << idx` is set in the serialized
/// effective mask (which contains real bits only), so querying a virtual modifier backward
/// always returned `0`. Depressing `1 << index` triggers `mod_mask_get_effective` on every
/// release, returning the exact mapped real-modifier bits (or `0` when unmapped or `index >= 32`).
#[doc(hidden)] pub fn probe_vmod_mask(mut effective_for: impl FnMut(u32) -> u32, index: u32) -> u32 {
    let Some(bit) = 1u32.checked_shl(index) else {
        return 0;
    };
    effective_for(bit) & 0xff
}

/// Resolves XKB virtual-modifier bitmasks using caller-provided `mod_index(name)` and
/// `effective_for(depressed)` probes.
#[doc(hidden)] pub fn resolve_masks_with(
    mut mod_index: impl FnMut(&str) -> Option<u32>,
    mut effective_for: impl FnMut(u32) -> u32,
) -> ResolvedModMasks {
    let mut mask_for = |name: &str| -> Option<u32> {
        let idx = mod_index(name)?;
        if idx < 8 {
            return Some(1u32 << idx);
        }
        Some(probe_vmod_mask(&mut effective_for, idx))
    };
    let raw = RawModMasks {
        alt: mask_for("Alt"),
        super_mod: mask_for("Super"),
        hyper: mask_for("Hyper"),
        meta: mask_for("Meta"),
        level_three: mask_for("LevelThree"),
        scroll_lock: mask_for("ScrollLock"),
        mod1: mask_for("Mod1").unwrap_or(0),
        mod4: mask_for("Mod4").unwrap_or(0),
        mod5: mask_for("Mod5").unwrap_or(0),
    };
    resolve_mod_masks(raw)
}

/// Probes a dynamically loaded `libxkbcommon` keymap once to resolve disjoint `Alt`, `Super`,
/// `Hyper`, `Meta`, `AltGraph` (`LevelThree`), and `ScrollLock` real-modifier bitmasks.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn resolve_keymap_masks(keymap: &winit::unix::xkb::Keymap) -> ResolvedModMasks {
    use winit::unix::xkb;
    let Some(mut probe) = xkb::State::new(keymap) else {
        return ResolvedModMasks::fallback();
    };
    resolve_masks_with(
        |name| {
            let idx = keymap.mod_get_index(name);
            (idx != xkb::MOD_INVALID).then_some(idx)
        },
        |depressed| {
            probe.update_mask(depressed, 0, 0, 0, 0, 0);
            probe.serialize_mods(xkb::STATE_MODS_EFFECTIVE)
        },
    )
}
