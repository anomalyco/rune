//! Pure resolution of Linux XKB virtual modifier mappings (`Alt`, `Super`, `Hyper`, `Meta`).
//!
//! XKB carries only eight real modifier bits (`Shift`, `Lock`, `Control`, `Mod1`–`Mod5`) over the
//! wire, while layouts bind virtual modifiers (`Super`, `Hyper`, `Meta`, `Alt`) onto those bits.
//! Resolving the keymap's real-bit masks into disjoint buckets ensures:
//! - `caps:hyper` / modern `xkeyboard-config` (`Super` on `Mod4`, `Hyper` on `Mod3`) reports
//!   `Hyper` without setting `Mods::logo`;
//! - `altwin:hyper_win` / `altwin:meta_win` (`Super` unmapped, `Hyper` or `Meta` on `Mod4`)
//!   reports `Hyper` or `Meta` without falsely setting `Mods::logo`;
//! - legacy layouts that alias `Hyper` onto `Super`'s `Mod4` or `Meta` onto `Alt`'s `Mod1` keep
//!   `Super` and `Alt` working without fabricating false `Hyper` or `Meta` flags;
//! - minimal keymaps without virtual modifier declarations fall back to `Mod1` for `Alt` and
//!   `Mod4` for `Super`.

/// Raw real-modifier bitmasks (bits `0..8`) probed once from an XKB keymap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RawModMasks {
    /// Virtual `"Alt"` real-modifier bitmask (`None` if undeclared, `Some(0)` if unmapped).
    pub alt: Option<u32>,
    /// Virtual `"Super"` real-modifier bitmask (`None` if undeclared, `Some(0)` if unmapped).
    pub super_mod: Option<u32>,
    /// Virtual `"Hyper"` real-modifier bitmask (`None` if undeclared, `Some(0)` if unmapped).
    pub hyper: Option<u32>,
    /// Virtual `"Meta"` real-modifier bitmask (`None` if undeclared, `Some(0)` if unmapped).
    pub meta: Option<u32>,
    /// Real `"Mod1"` bitmask (typically `1 << 3`), used only as a fallback when `"Alt"` is undeclared.
    pub mod1: u32,
    /// Real `"Mod4"` bitmask (typically `1 << 6`), used only as a fallback when `"Super"` is undeclared.
    pub mod4: u32,
}

/// Resolved, disjoint real-modifier bitmasks for evaluating `xkb_state_serialize_mods(EFFECTIVE)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ResolvedModMasks {
    pub alt: u32,
    pub super_mod: u32,
    pub hyper: u32,
    pub meta: u32,
}

impl ResolvedModMasks {
    /// Standard fallback when no keymap is available yet: `Alt = Mod1`, `Super = Mod4`.
    pub(crate) const fn fallback() -> Self {
        Self { alt: 1 << 3, super_mod: 1 << 6, hyper: 0, meta: 0 }
    }

    #[inline]
    pub(crate) const fn alt_active(self, effective: u32) -> bool {
        self.alt != 0 && (effective & self.alt) == self.alt
    }

    #[inline]
    pub(crate) const fn super_active(self, effective: u32) -> bool {
        self.super_mod != 0 && (effective & self.super_mod) == self.super_mod
    }

    #[inline]
    pub(crate) const fn hyper_active(self, effective: u32) -> bool {
        self.hyper != 0 && (effective & self.hyper) == self.hyper
    }

    #[inline]
    pub(crate) const fn meta_active(self, effective: u32) -> bool {
        self.meta != 0 && (effective & self.meta) == self.meta
    }
}

/// Resolves raw XKB virtual-modifier bitmasks into disjoint effective bitmasks.
pub(crate) const fn resolve_mod_masks(raw: RawModMasks) -> ResolvedModMasks {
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
    ResolvedModMasks { alt, super_mod, hyper, meta }
}

/// Probes a virtual modifier's real-modifier bitmask using a callback that reports whether the
/// virtual modifier is active when `depressed` is set as the sole depressed real-modifier mask.
/// Handles unmapped (0), single-bit, and multi-bit virtual modifier mappings.
pub(crate) fn probe_vmod_mask(mut is_active: impl FnMut(u32) -> bool) -> u32 {
    let mut mask = 0u32;
    for bit in 0..8u32 {
        if is_active(1u32 << bit) {
            mask |= 1u32 << bit;
        }
    }
    if mask == 0 && is_active(0xff) {
        for bit in 0..8u32 {
            if !is_active(0xff & !(1u32 << bit)) {
                mask |= 1u32 << bit;
            }
        }
    }
    mask
}

/// Probes an `xkbcommon` keymap once to resolve disjoint `Alt`, `Super`, `Hyper`, and `Meta`
/// real-modifier bitmasks.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) fn resolve_keymap_masks(keymap: &xkbcommon::xkb::Keymap) -> ResolvedModMasks {
    use xkbcommon::xkb;
    let mut probe = xkb::State::new(keymap);
    let mut mask_for = |name: &str| -> Option<u32> {
        let idx = keymap.mod_get_index(name);
        if idx == xkb::MOD_INVALID {
            return None;
        }
        if idx < 8 {
            return Some(1u32 << idx);
        }
        Some(probe_vmod_mask(|depressed| {
            probe.update_mask(depressed, 0, 0, 0, 0, 0);
            probe.mod_index_is_active(idx, xkb::STATE_MODS_EFFECTIVE)
        }))
    };
    let raw = RawModMasks {
        alt: mask_for("Alt"),
        super_mod: mask_for("Super"),
        hyper: mask_for("Hyper"),
        meta: mask_for("Meta"),
        mod1: mask_for(xkb::MOD_NAME_ALT).unwrap_or(0),
        mod4: mask_for(xkb::MOD_NAME_LOGO).unwrap_or(0),
    };
    resolve_mod_masks(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOD1: u32 = 1 << 3;
    const MOD3: u32 = 1 << 5;
    const MOD4: u32 = 1 << 6;
    const MOD5: u32 = 1 << 7;

    #[test]
    fn caps_hyper_keeps_super_mod4_and_hyper_mod3_completely_distinct() {
        let masks = resolve_mod_masks(RawModMasks {
            alt: Some(MOD1),
            super_mod: Some(MOD4),
            hyper: Some(MOD3),
            meta: Some(MOD1),
            mod1: MOD1,
            mod4: MOD4,
        });
        assert_eq!(masks, ResolvedModMasks { alt: MOD1, super_mod: MOD4, hyper: MOD3, meta: 0 });
        // Holding Hyper (Mod3) does NOT set Super (Mods::logo).
        assert!(!masks.super_active(MOD3));
        assert!(masks.hyper_active(MOD3));
        assert!(!masks.meta_active(MOD3));
        assert!(!masks.alt_active(MOD3));
        // Holding Super (Mod4) sets Super and NOT Hyper.
        assert!(masks.super_active(MOD4));
        assert!(!masks.hyper_active(MOD4));
        // Holding both Super + Hyper sets both independently.
        assert!(masks.super_active(MOD3 | MOD4));
        assert!(masks.hyper_active(MOD3 | MOD4));
        // Holding Alt (Mod1) sets Alt and NOT Meta when Meta aliases Mod1.
        assert!(masks.alt_active(MOD1));
        assert!(!masks.meta_active(MOD1));
    }

    #[test]
    fn altwin_hyper_win_and_meta_win_on_mod4_do_not_falsely_set_super() {
        let hyper_win = resolve_mod_masks(RawModMasks {
            alt: Some(MOD1),
            super_mod: Some(0),
            hyper: Some(MOD4),
            meta: Some(MOD1),
            mod1: MOD1,
            mod4: MOD4,
        });
        assert!(!hyper_win.super_active(MOD4), "Hyper on Mod4 must not set Super");
        assert!(hyper_win.hyper_active(MOD4));
        assert!(!hyper_win.meta_active(MOD4));

        let meta_win = resolve_mod_masks(RawModMasks {
            alt: Some(MOD1),
            super_mod: Some(0),
            hyper: Some(0),
            meta: Some(MOD4),
            mod1: MOD1,
            mod4: MOD4,
        });
        assert!(!meta_win.super_active(MOD4), "Meta on Mod4 must not set Super");
        assert!(!meta_win.hyper_active(MOD4));
        assert!(meta_win.meta_active(MOD4));
        assert!(!meta_win.alt_active(MOD4));
    }

    #[test]
    fn legacy_shared_mod4_preserves_super_without_fabricating_hyper() {
        let legacy = resolve_mod_masks(RawModMasks {
            alt: Some(MOD1),
            super_mod: Some(MOD4),
            hyper: Some(MOD4),
            meta: Some(MOD1),
            mod1: MOD1,
            mod4: MOD4,
        });
        assert!(legacy.super_active(MOD4));
        assert!(!legacy.hyper_active(MOD4));
        assert!(!legacy.meta_active(MOD1));
    }

    #[test]
    fn distinct_super_hyper_and_meta_all_work_simultaneously() {
        let masks = resolve_mod_masks(RawModMasks {
            alt: Some(MOD1),
            super_mod: Some(MOD4),
            hyper: Some(MOD3),
            meta: Some(MOD5),
            mod1: MOD1,
            mod4: MOD4,
        });
        assert_eq!(masks, ResolvedModMasks { alt: MOD1, super_mod: MOD4, hyper: MOD3, meta: MOD5 });
        let all = MOD1 | MOD3 | MOD4 | MOD5;
        assert!(masks.alt_active(all) && masks.super_active(all) && masks.hyper_active(all) && masks.meta_active(all));
        assert!(!masks.super_active(MOD3 | MOD5));
        assert!(masks.hyper_active(MOD3) && !masks.meta_active(MOD3));
        assert!(masks.meta_active(MOD5) && !masks.hyper_active(MOD5));
    }

    #[test]
    fn minimal_keymap_without_vmods_falls_back_to_mod1_and_mod4() {
        let minimal = resolve_mod_masks(RawModMasks {
            alt: None,
            super_mod: None,
            hyper: None,
            meta: None,
            mod1: MOD1,
            mod4: MOD4,
        });
        assert_eq!(minimal, ResolvedModMasks::fallback());
        assert!(minimal.alt_active(MOD1) && minimal.super_active(MOD4));
        assert!(!minimal.hyper_active(MOD3) && !minimal.meta_active(MOD1));

        // If only Hyper is declared on Mod4 without Super, Mod4 belongs to Hyper.
        let hyper_only = resolve_mod_masks(RawModMasks {
            alt: None,
            super_mod: None,
            hyper: Some(MOD4),
            meta: None,
            mod1: MOD1,
            mod4: MOD4,
        });
        assert!(!hyper_only.super_active(MOD4));
        assert!(hyper_only.hyper_active(MOD4));
    }

    #[test]
    fn probe_vmod_mask_recovers_unmapped_single_and_multi_bit_mappings() {
        assert_eq!(probe_vmod_mask(|_| false), 0);
        assert_eq!(probe_vmod_mask(|dep| (dep & MOD3) == MOD3), MOD3);
        assert_eq!(probe_vmod_mask(|dep| (dep & (MOD3 | MOD4)) == (MOD3 | MOD4)), MOD3 | MOD4);
        assert_eq!(probe_vmod_mask(|dep| (dep & (MOD3 | MOD4)) != 0), MOD3 | MOD4);
    }
}
