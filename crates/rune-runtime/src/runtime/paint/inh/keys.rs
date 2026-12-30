//! Inherited paint-state key hashing (`inh_base_key`, `inh_keys`, `inh_key`) and deterministic XOR masking
//! for `(InhCold::rigid_gliding, InhCold::rigid_corr)` so `ShiftMode::Offscreen` stays invariant
//! across Windfoil rigid-glide transitions while onscreen `PaintKeep` matching remains exact.

use std::hash::Hasher;

use super::{Inh, InhCold, InhMod};
#[cfg(debug_assertions)]
use super::{resolve_inh_clips, resolve_inh_mod};

#[inline(always)]
fn hash_f32s(h: &mut rune_motion::Fx, v: &[f32]) {
    let (pairs, remainder) = v.as_chunks::<2>();
    for p in pairs {
        h.write_u64(u64::from(p[0].to_bits()) | u64::from(p[1].to_bits()) << 32);
    }
    if let [x] = remainder {
        h.write_u32(x.to_bits());
    }
}

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
/// Order-independent XOR mask for `InhCold::growth_bottom` in `inh_keys`'s `inh_base`.
/// `None` maps to `0`; `Some(gb)` hashes a finiteness tag and `gb.to_bits()` through `Fx`
/// (clamped non-zero so `Some(_)` never collides with `None`).
#[inline(always)]
#[doc(hidden)] pub fn mix_growth_bottom(gb: Option<f32>) -> u64 {
    let Some(gb) = gb else { return 0 };
    let mut h = rune_motion::Fx::default();
    h.write_u8(if gb.is_finite() { 1 } else { 2 });
    h.write_u32(gb.to_bits());
    let m = h.finish();
    if m == 0 { 1 } else { m }
}

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn inh_key_from_base(
    base: u64,
    origin: [f32; 4],
    scroll_err: [f64; 2],
    snap_shift_int: i64,
    contain_x: [f32; 4],
    group_rect: [f32; 4],
    clip: [f32; 4],
    paint_clip: [f32; 4],
    fade_origin: [f32; 4],
    paint_fade_origin: [f32; 4],
) -> u64 {
    let mut h = rune_motion::Fx::default();
    h.write_u64(base);
    hash_f32s(&mut h, &origin);
    for v in scroll_err {
        h.write_u64(if v == 0.0 { 0 } else { v.to_bits() });
    }
    h.write_i64(snap_shift_int);
    hash_f32s(&mut h, &contain_x);
    hash_f32s(&mut h, &group_rect);
    hash_f32s(&mut h, &clip);
    hash_f32s(&mut h, &paint_clip);
    hash_f32s(&mut h, &fade_origin);
    hash_f32s(&mut h, &paint_fade_origin);
    h.finish()
}

#[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
#[inline(always)]
#[doc(hidden)] pub fn mix_growth_bottom(_gb: Option<f32>) -> u64 {
    0
}

#[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
#[inline]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn inh_key_from_base(
    base: u64,
    _origin: [f32; 4],
    _scroll_err: [f64; 2],
    _snap_shift_int: i64,
    _contain_x: [f32; 4],
    _group_rect: [f32; 4],
    _clip: [f32; 4],
    _paint_clip: [f32; 4],
    _fade_origin: [f32; 4],
    _paint_fade_origin: [f32; 4],
) -> u64 {
    base
}

/// Deterministic, order-independent 64-bit XOR mask for `(InhCold::rigid_gliding,
/// InhCold::rigid_corr)` folded into `inh_base`.
///
/// Returns `0` when `rigid_gliding == [false, false]` and `rigid_corr == [0.0, 0.0]`
/// (canonicalizing `-0.0` to `+0.0` to match `InhCold` interning and `shift::f32_same`).
/// All other combinations hash through a domain-separated `Fx` and clamp `0 -> 1` so active
/// glide state never collides with the resting identity mask.
#[inline(always)]
#[doc(hidden)] pub fn rigid_glide_mask(rigid_gliding: [bool; 2], rigid_corr: [f32; 2]) -> u64 {
    let b0 = if rigid_corr[0] == 0.0 { 0 } else { rigid_corr[0].to_bits() };
    let b1 = if rigid_corr[1] == 0.0 { 0 } else { rigid_corr[1].to_bits() };
    if rigid_gliding == [false; 2] && (b0 | b1) == 0 {
        return 0;
    }
    let mut h = rune_motion::Fx::default();
    h.write_u8(0x50 | u8::from(rigid_gliding[0]) | (u8::from(rigid_gliding[1]) << 1));
    h.write_u64(u64::from(b0) | (u64::from(b1) << 32));
    let m = h.finish();
    if m == 0 { 1 } else { m }
}

/// Mixes `(rigid_gliding, rigid_corr)` into `base_no_rigid` via a bijective 64-bit XOR mask.
/// Unmask with `inh_base ^ rigid_glide_mask(rigid_gliding, rigid_corr)`.
#[inline(always)]
#[doc(hidden)] pub fn mix_rigid_glide(
    base_no_rigid: u64,
    rigid_gliding: [bool; 2],
    rigid_corr: [f32; 2],
) -> u64 {
    base_no_rigid ^ rigid_glide_mask(rigid_gliding, rigid_corr)
}

/// Deterministic, order-independent 64-bit XOR mask for `(Inh::opacity, InhMod::hit_opacity)`
/// folded into `inh_base`. Returns `0` when both equal `1.0` bit-for-bit (steady state); all
/// other pairs hash with domain tag `0x61` and clamp `0 -> 1`.
#[inline(always)]
#[doc(hidden)] pub fn mix_eff_opacity(opacity: f32, hit_opacity: f32) -> u64 {
    const ONE: u32 = 1.0_f32.to_bits();
    let (ob, hb) = (opacity.to_bits(), hit_opacity.to_bits());
    if ob == ONE && hb == ONE {
        return 0;
    }
    let mut h = rune_motion::Fx::default();
    h.write_u8(0x61);
    h.write_u64(u64::from(ob) | (u64::from(hb) << 32));
    let m = h.finish();
    if m == 0 { 1 } else { m }
}

/// Deterministic, order-independent 64-bit XOR mask for `InhCold::rounded` folded into `inh_base`.
/// Returns `0` for `None`; `Some((mask, radii))` hashes with domain tag `0x62` and clamps `0 -> 1`
/// so `shift::plan` can unmask a moving or resizing ancestor rounded clip after verifying safety.
#[inline(always)]
#[doc(hidden)] pub fn mix_round_mask(rounded: Option<([f32; 4], [f32; 4])>) -> u64 {
    let Some((mask, radii)) = rounded else { return 0 };
    let mut h = rune_motion::Fx::default();
    h.write_u8(0x62);
    hash_f32s(&mut h, &mask);
    hash_f32s(&mut h, &radii);
    let m = h.finish();
    if m == 0 { 1 } else { m }
}

/// Deterministic, order-independent 64-bit XOR mask for the window-coordinate scale anchor
/// positions on `InhCold` (`anchor`, `anchor_to`, `still.{1,2}`, `held.{1,2}`, `exact_anchor_y`,
/// `exact_anchor_to_y`). Scale factors (`still.0`, `held.0`) and `has_exact_anchor` stay hashed
/// directly in `inh_base_key`. Returns `0` when every anchor position is at the default zero.
#[inline(always)]
#[doc(hidden)] pub fn mix_scale_anchors(c: &InhCold) -> u64 {
    let f2_bits = |a: [f32; 2]| a[0].to_bits() | a[1].to_bits();
    let ea = if c.exact_anchor_y == 0.0 { 0 } else { c.exact_anchor_y.to_bits() };
    let eat = if c.exact_anchor_to_y == 0.0 { 0 } else { c.exact_anchor_to_y.to_bits() };
    let any_f32 = f2_bits(c.anchor)
        | f2_bits(c.anchor_to)
        | f2_bits(c.still.1)
        | f2_bits(c.still.2)
        | f2_bits(c.held.1)
        | f2_bits(c.held.2);
    if any_f32 == 0 && (ea | eat) == 0 {
        return 0;
    }
    let mut h = rune_motion::Fx::default();
    h.write_u8(0x63);
    hash_f32s(&mut h, &c.anchor);
    hash_f32s(&mut h, &c.anchor_to);
    hash_f32s(&mut h, &c.still.1);
    hash_f32s(&mut h, &c.still.2);
    hash_f32s(&mut h, &c.held.1);
    hash_f32s(&mut h, &c.held.2);
    h.write_u64(ea);
    h.write_u64(eat);
    let m = h.finish();
    if m == 0 { 1 } else { m }
}

/// The translation-invariant base bits of what a node inherits (the second element of
/// [`inh_keys`]). Hashes `cold` and `m` by value (never by handle index) and skips cold hashing
/// when `is_default_cold`.
#[doc(hidden)] pub fn inh_base_key(
    p: &Inh,
    m: &InhMod,
    c: &InhCold,
    is_default_cold: bool,
) -> u64 {
    let mut h = rune_motion::Fx::default();
    hash_f32s(&mut h, &[m.paint_opacity, m.scale, m.group]);
    h.write_u32(m.mark);
    h.write_u32(m.turn);
    h.write_u8(p.scale_motion as u8);
    h.write_u8(p.flags);
    let base_default = is_default_cold || c.is_base_default_sans_clip_spill();
    if base_default {
        h.write_u8(0);
    } else {
        h.write_u8(1);
        hash_f32s(&mut h, &[c.first_fade, c.blur, c.brightness, c.pressed, c.scale_target]);
        for a in [c.fade, c.paint_fade] {
            hash_f32s(&mut h, &a);
        }
        h.write_u8(
            u8::from(c.group_hidden)
                | (u8::from(c.scale_lands_at_one) << 1)
                | (u8::from(c.in_scroll) << 2)
                | (u8::from(c.has_exact_anchor) << 3)
                | (u8::from(c.screen_units.non_scaling_strokes) << 4)
                | (u8::from(c.screen_units.screen_text) << 5)
                | (u8::from(c.target_opacity_hidden) << 6),
        );
        hash_f32s(&mut h, &c.cover);
        hash_f32s(&mut h, &c.press_off_by);
        hash_f32s(&mut h, &[c.snap_steady[1], c.snap_contain[1]]);
        hash_f32s(&mut h, &c.snap_offset);
        hash_f32s(&mut h, &[c.snap_phase]);
        // `scroll_dy_err` and `scroll_rigid_err` carry `f32` sum residuals that change on every
        // scroll step inside a virtual list at non-dyadic scales. Below 1/1024 pt (covering all
        // shift-eligible window-relative offsets < 8192 pt), hash only their scroll-invariant
        // non-rigid difference (`scroll_dy_err - scroll_rigid_err`, quantized to 1e-11 pt so
        // `virtual_sub_err` stays stable across `f64` cancellation), keeping `inh_base` a pure
        // function of `InhCold` (required by `keep_scan::InhBaseKey`) while still hashing large
        // residuals verbatim so unshifted `keep_copy` never fires across sub-ULP steps at huge
        // offsets.
        let small_scroll_err =
            c.scroll_dy_err.abs() < 1.0 / 1024.0 && c.scroll_rigid_err.abs() < 1.0 / 1024.0;
        h.write_u8(u8::from(small_scroll_err));
        if small_scroll_err {
            let err_diff = c.scroll_dy_err - c.scroll_rigid_err;
            h.write_i64((err_diff * 1e11).round() as i64);
        } else {
            for v in [c.scroll_dy_err, c.scroll_rigid_err] {
                h.write_u64(if v == 0.0 { 0 } else { v.to_bits() });
            }
        }
        for v in [c.snap_phase_err, c.snap_phase_exact] {
            h.write_u64(if v == 0.0 { 0 } else { v.to_bits() });
        }
        match c.outer {
            Some(o) => { h.write_u8(1); for a in o { hash_f32s(&mut h, &a); } }
            None => h.write_u8(0),
        }
        match c.press_to {
            Some(col) => { h.write_u8(1); hash_f32s(&mut h, &[col.r, col.g, col.b, col.a]); }
            None => h.write_u8(0),
        }
        match c.color_matrix {
            Some(cm) => { h.write_u8(1); std::hash::Hash::hash(&cm, &mut h); }
            None => h.write_u8(0),
        }
        h.write_u8(u8::from(c.smart_invert_exempt));
        match c.font_smoothing {
            Some(mode) => { h.write_u8(1); std::hash::Hash::hash(&mode, &mut h); }
            None => h.write_u8(0),
        }
        hash_f32s(&mut h, &[c.still.0, c.held.0]);
        h.write_u32(c.snap_layer);
        match &c.snap_parent {
            Some(sp) => { h.write_u8(1); sp.hash_bits(&mut h); }
            None => h.write_u8(0),
        }
    }
    let base_no_rigid = h.finish()
        ^ mix_growth_bottom(c.growth_bottom)
        ^ mix_eff_opacity(p.opacity, m.hit_opacity)
        ^ mix_round_mask(c.rounded)
        ^ mix_scale_anchors(c);
    mix_rigid_glide(base_no_rigid, c.rigid_gliding, c.rigid_corr)
}

/// The bits of what a node inherits, returning `(full, without_scroll_translation)`.
/// Hashes `cold` and `m` by value (never by handle index) and skips cold hashing when `is_default_cold`.
#[inline]
#[doc(hidden)] pub fn inh_keys(
    p: &Inh,
    m: &InhMod,
    c: &InhCold,
    is_default_cold: bool,
    clips: ([f32; 4], [f32; 4]),
) -> (u64, u64) {
    let base = inh_base_key(p, m, c, is_default_cold);
    let full = inh_key_from_base(base, [p.dx, p.dy, p.rigid[0], p.rigid[1]], [c.scroll_dy_err, c.scroll_rigid_err], c.snap_shift_int, [c.snap_steady[0], c.snap_contain[0], 0.0, 0.0], c.group_rect, clips.0, clips.1, c.fade_origin, c.paint_fade_origin);
    (full, base)
}

/// The bits of what a node inherits, resolving `p.clip_id` and `p.cold` against their tables.
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn inh_key(
    p: &Inh,
    mods_table: &[InhMod],
    clips_table: &[([f32; 4], [f32; 4])],
    cold_table: &[InhCold],
) -> u64 {
    let m = resolve_inh_mod(p, mods_table);
    let clips = resolve_inh_clips(p, clips_table, cold_table);
    match p.cold.checked_sub(1).and_then(|k| cold_table.get(k as usize)) {
        Some(c) => inh_keys(p, m, c, c.is_default_sans_clip_spill(), clips).0,
        None => inh_keys(p, m, &InhCold::DEFAULT, true, clips).0,
    }
}
