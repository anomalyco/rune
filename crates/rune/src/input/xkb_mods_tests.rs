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
