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
pub(crate) struct RawModMasks {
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
pub(crate) struct ResolvedModMasks {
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
    pub(crate) const fn fallback() -> Self {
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

    #[inline]
    pub(crate) const fn alt_graph_active(self, effective: u32) -> bool {
        self.alt_graph != 0 && (effective & self.alt_graph) == self.alt_graph
    }

    #[inline]
    pub(crate) const fn scroll_lock_active(self, effective: u32) -> bool {
        self.scroll_lock != 0 && (effective & self.scroll_lock) == self.scroll_lock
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
pub(crate) fn probe_vmod_mask(mut effective_for: impl FnMut(u32) -> u32, index: u32) -> u32 {
    let Some(bit) = 1u32.checked_shl(index) else {
        return 0;
    };
    effective_for(bit) & 0xff
}

/// Resolves XKB virtual-modifier bitmasks using caller-provided `mod_index(name)` and
/// `effective_for(depressed)` probes.
pub(crate) fn resolve_masks_with(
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
pub(crate) fn resolve_keymap_masks(
    keymap: &crate::platform::layer_shell::xkb::Keymap,
) -> ResolvedModMasks {
    use crate::platform::layer_shell::xkb;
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

#[cfg(test)]
mod tests {
    use super::*;

    const MOD1: u32 = 1 << 3;
    const MOD3: u32 = 1 << 5;
    const MOD4: u32 = 1 << 6;
    const MOD5: u32 = 1 << 7;

    /// Minimal faithful model of `libxkbcommon`'s modifier table and `mod_mask_get_effective`,
    /// covering both `< 1.8` (where `xkb_state_mod_index_is_active` only tests the serialized
    /// real-bit mask and returns `false` for every virtual modifier) and `>= 1.8` (where it
    /// checks `mod->mapping`).
    struct MockXkbKeymap {
        vmods: Vec<(&'static str, u32)>,
        real_mods: bool,
    }

    impl MockXkbKeymap {
        fn new(vmods: &[(&'static str, u32)]) -> Self {
            Self { vmods: vmods.to_vec(), real_mods: true }
        }

        fn mod_index(&self, name: &str) -> Option<u32> {
            if self.real_mods {
                let real = match name {
                    "Shift" => Some(0),
                    "Lock" => Some(1),
                    "Control" => Some(2),
                    "Mod1" => Some(3),
                    "Mod2" => Some(4),
                    "Mod3" => Some(5),
                    "Mod4" => Some(6),
                    "Mod5" => Some(7),
                    _ => None,
                };
                if real.is_some() {
                    return real;
                }
            }
            self.vmods.iter().position(|(n, _)| *n == name).map(|i| 8 + i as u32)
        }

        /// Exact equivalent of libxkbcommon's `mod_mask_get_effective` on both `< 1.8` and `>= 1.8`.
        fn effective_for(&self, depressed: u32) -> u32 {
            let mut eff = depressed & 0xff;
            for (i, &(_, mapping)) in self.vmods.iter().enumerate() {
                let idx = 8 + i as u32;
                if idx < 32 && (depressed & (1u32 << idx)) != 0 {
                    eff |= mapping;
                }
            }
            eff
        }

        /// Models `xkb_state_mod_index_is_active` before libxkbcommon 1.8: checks only
        /// `(effective & (1 << idx)) != 0`, which is always false for `idx >= 8`.
        fn mod_index_is_active_pre_1_8(&self, effective: u32, idx: u32) -> bool {
            1u32.checked_shl(idx).is_some_and(|bit| (effective & bit) != 0)
        }

        /// Models `xkb_state_mod_index_is_active` from libxkbcommon 1.8 onward: checks
        /// `(effective & mapping) == mapping` for mapped modifiers.
        fn mod_index_is_active_1_8_plus(&self, effective: u32, idx: u32) -> bool {
            let mapping = if idx < 8 {
                1u32 << idx
            } else {
                self.vmods.get((idx - 8) as usize).map_or(0, |&(_, m)| m)
            };
            mapping != 0 && (effective & mapping) == mapping
        }
    }

    #[test]
    fn caps_hyper_keeps_super_mod4_and_hyper_mod3_completely_distinct() {
        let masks = resolve_mod_masks(RawModMasks {
            alt: Some(MOD1),
            super_mod: Some(MOD4),
            hyper: Some(MOD3),
            meta: Some(MOD1),
            level_three: Some(MOD5),
            scroll_lock: Some(0),
            mod1: MOD1,
            mod4: MOD4,
            mod5: MOD5,
        });
        assert_eq!(
            masks,
            ResolvedModMasks {
                alt: MOD1,
                super_mod: MOD4,
                hyper: MOD3,
                meta: 0,
                alt_graph: MOD5,
                scroll_lock: 0,
            }
        );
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
        assert!(masks.alt_graph_active(MOD5));
    }

    #[test]
    fn altwin_hyper_win_and_meta_win_on_mod4_do_not_falsely_set_super() {
        let hyper_win = resolve_mod_masks(RawModMasks {
            alt: Some(MOD1),
            super_mod: Some(0),
            hyper: Some(MOD4),
            meta: Some(MOD1),
            level_three: Some(MOD5),
            scroll_lock: Some(0),
            mod1: MOD1,
            mod4: MOD4,
            mod5: MOD5,
        });
        assert!(!hyper_win.super_active(MOD4), "Hyper on Mod4 must not set Super");
        assert!(hyper_win.hyper_active(MOD4));
        assert!(!hyper_win.meta_active(MOD4));

        let meta_win = resolve_mod_masks(RawModMasks {
            alt: Some(MOD1),
            super_mod: Some(0),
            hyper: Some(0),
            meta: Some(MOD4),
            level_three: Some(MOD5),
            scroll_lock: Some(0),
            mod1: MOD1,
            mod4: MOD4,
            mod5: MOD5,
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
            level_three: Some(MOD5),
            scroll_lock: Some(0),
            mod1: MOD1,
            mod4: MOD4,
            mod5: MOD5,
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
            level_three: Some(0),
            scroll_lock: Some(0),
            mod1: MOD1,
            mod4: MOD4,
            mod5: MOD5,
        });
        assert_eq!(
            masks,
            ResolvedModMasks {
                alt: MOD1,
                super_mod: MOD4,
                hyper: MOD3,
                meta: MOD5,
                alt_graph: 0,
                scroll_lock: 0,
            }
        );
        let all = MOD1 | MOD3 | MOD4 | MOD5;
        assert!(
            masks.alt_active(all)
                && masks.super_active(all)
                && masks.hyper_active(all)
                && masks.meta_active(all)
        );
        assert!(!masks.super_active(MOD3 | MOD5));
        assert!(masks.hyper_active(MOD3) && !masks.meta_active(MOD3));
        assert!(masks.meta_active(MOD5) && !masks.hyper_active(MOD5));
        assert!(!masks.alt_graph_active(MOD5));
    }

    #[test]
    fn minimal_keymap_without_vmods_falls_back_to_mod1_mod4_and_mod5() {
        let minimal = resolve_mod_masks(RawModMasks {
            alt: None,
            super_mod: None,
            hyper: None,
            meta: None,
            level_three: None,
            scroll_lock: None,
            mod1: MOD1,
            mod4: MOD4,
            mod5: MOD5,
        });
        assert_eq!(minimal, ResolvedModMasks::fallback());
        assert!(minimal.alt_active(MOD1) && minimal.super_active(MOD4));
        assert!(minimal.alt_graph_active(MOD5));
        assert!(!minimal.hyper_active(MOD3) && !minimal.meta_active(MOD1));

        // If only Hyper is declared on Mod4 without Super, Mod4 belongs to Hyper.
        let hyper_only = resolve_mod_masks(RawModMasks {
            alt: None,
            super_mod: None,
            hyper: Some(MOD4),
            meta: None,
            level_three: None,
            scroll_lock: None,
            mod1: MOD1,
            mod4: MOD4,
            mod5: MOD5,
        });
        assert!(!hyper_only.super_active(MOD4));
        assert!(hyper_only.hyper_active(MOD4));
        assert!(hyper_only.alt_active(MOD1));
        assert!(hyper_only.alt_graph_active(MOD5));

        // If only Meta is declared on Mod5 without LevelThree, Mod5 belongs to Meta.
        let meta_mod5 = resolve_mod_masks(RawModMasks {
            alt: None,
            super_mod: None,
            hyper: None,
            meta: Some(MOD5),
            level_three: None,
            scroll_lock: None,
            mod1: MOD1,
            mod4: MOD4,
            mod5: MOD5,
        });
        assert!(meta_mod5.meta_active(MOD5));
        assert!(!meta_mod5.alt_graph_active(MOD5));
    }

    #[test]
    fn probe_vmod_mask_recovers_unmapped_single_and_multi_bit_mappings() {
        assert_eq!(probe_vmod_mask(|_| 0, 8), 0);
        assert_eq!(probe_vmod_mask(|dep| if dep == (1 << 8) { MOD1 } else { 0 }, 8), MOD1);
        assert_eq!(
            probe_vmod_mask(|dep| if dep == (1 << 15) { MOD3 | MOD4 } else { 0 }, 15),
            MOD3 | MOD4
        );
        // Any echoed high virtual bit (>= 0x100) is stripped, leaving only real bits 0..8.
        assert_eq!(probe_vmod_mask(|dep| dep | MOD1, 8), MOD1);
        assert_eq!(probe_vmod_mask(|dep| dep, 14), 0);
        // Out-of-range modifier indices return 0 without shift overflow.
        assert_eq!(probe_vmod_mask(|_| 0xff, 32), 0);
        assert_eq!(probe_vmod_mask(|_| 0xff, u32::MAX), 0);
    }

    #[test]
    fn forward_probing_matches_libxkbcommon_pre_1_8_and_1_8_plus_identically() {
        // Standard caps:hyper layout with LevelThree on Mod5 and ScrollLock unmapped.
        let caps_hyper = MockXkbKeymap::new(&[
            ("NumLock", 1 << 4),
            ("Alt", MOD1),
            ("LevelThree", MOD5),
            ("ScrollLock", 0),
            ("Meta", MOD1),
            ("Super", MOD4),
            ("Hyper", MOD3),
        ]);

        // Verify the exact libxkbcommon < 1.8 bug condition: mod_index_is_active returns false
        // for virtual Alt/Super/Hyper/LevelThree even when Mod1/Mod4/Mod3/Mod5 are effective,
        // while 1.8+ returns true.
        let alt_idx = caps_hyper.mod_index("Alt").unwrap();
        let super_idx = caps_hyper.mod_index("Super").unwrap();
        let hyper_idx = caps_hyper.mod_index("Hyper").unwrap();
        let level3_idx = caps_hyper.mod_index("LevelThree").unwrap();
        assert!(!caps_hyper.mod_index_is_active_pre_1_8(MOD1, alt_idx));
        assert!(!caps_hyper.mod_index_is_active_pre_1_8(MOD4, super_idx));
        assert!(!caps_hyper.mod_index_is_active_pre_1_8(MOD3, hyper_idx));
        assert!(!caps_hyper.mod_index_is_active_pre_1_8(MOD5, level3_idx));
        assert!(caps_hyper.mod_index_is_active_1_8_plus(MOD1, alt_idx));
        assert!(caps_hyper.mod_index_is_active_1_8_plus(MOD4, super_idx));
        assert!(caps_hyper.mod_index_is_active_1_8_plus(MOD3, hyper_idx));
        assert!(caps_hyper.mod_index_is_active_1_8_plus(MOD5, level3_idx));

        // Forward probing recovers the exact same real-modifier masks on every libxkbcommon version.
        let resolved = resolve_masks_with(
            |name| caps_hyper.mod_index(name),
            |dep| caps_hyper.effective_for(dep),
        );
        assert_eq!(
            resolved,
            ResolvedModMasks {
                alt: MOD1,
                super_mod: MOD4,
                hyper: MOD3,
                meta: 0,
                alt_graph: MOD5,
                scroll_lock: 0,
            }
        );
        assert!(resolved.alt_active(MOD1));
        assert!(resolved.super_active(MOD4));
        assert!(resolved.hyper_active(MOD3));
        assert!(!resolved.super_active(MOD3));
        assert!(!resolved.meta_active(MOD1));
        assert!(resolved.alt_graph_active(MOD5));

        // altwin:meta_win: Alt=Mod1, Super=unmapped(0), Meta=Mod4, ScrollLock=Mod3.
        let meta_win = MockXkbKeymap::new(&[
            ("Alt", MOD1),
            ("Super", 0),
            ("Hyper", 0),
            ("Meta", MOD4),
            ("LevelThree", MOD5),
            ("ScrollLock", MOD3),
        ]);
        let resolved_meta = resolve_masks_with(
            |name| meta_win.mod_index(name),
            |dep| meta_win.effective_for(dep),
        );
        assert_eq!(
            resolved_meta,
            ResolvedModMasks {
                alt: MOD1,
                super_mod: 0,
                hyper: 0,
                meta: MOD4,
                alt_graph: MOD5,
                scroll_lock: MOD3,
            }
        );
        assert!(resolved_meta.alt_active(MOD1));
        assert!(!resolved_meta.super_active(MOD4));
        assert!(resolved_meta.meta_active(MOD4));
        assert!(resolved_meta.scroll_lock_active(MOD3));

        // Keymap without any virtual modifier declarations falls back to Mod1 / Mod4 / Mod5.
        let minimal = MockXkbKeymap::new(&[]);
        let resolved_minimal = resolve_masks_with(
            |name| minimal.mod_index(name),
            |dep| minimal.effective_for(dep),
        );
        assert_eq!(resolved_minimal, ResolvedModMasks::fallback());
    }
}