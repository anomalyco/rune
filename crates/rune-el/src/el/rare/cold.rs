//! Thread-local recycle pools, [`Empty`] defaults, and shared transition/motion preset
//! singletons for [`ElCold`], [`ElRare`], and [`ElColdSlot`].

use std::cell::RefCell;
use std::rc::Rc;

use rune_motion::{Anim, Blend, Curve, Effect, Reveal, Spring, SpringPair, Transition, Vec2, Velocity};

use crate::cold::{Cold, Empty};
use crate::el::visuals::slot::{
    COLD_POOL_GAUGE, ColdRcPool, clear_cold_rc_pool, park_cold_rc, pop_cold_rc, trim_cold_rc_pool,
};
use crate::el::{A11y, ImePurpose, OptionAsAlt, ScrollAxes, ScrollEdges, WindowDrag};

use super::{ElCold, ElColdSlot, ElColdSlotInner, ElRare, VirtualFlat};

/// Maximum recycled `Rc<ElCold>` allocations retained in TLS (`<= 160 B` payload + `16 B` `Rc`
/// header + `8 B` `Vec` slot = `<= 184 B`, `<= 184 KiB` on 64-bit; drained to `0 B` on idle
/// `rest()`).
pub(super) const MAX_EL_COLD_POOL_LEN: usize = 1_024;

/// Maximum recycled `Rc<ElColdSlotInner>` allocations retained in TLS for `El::cold` (`~248 B`
/// payload + `16 B` `Rc` header + `8 B` `Vec` slot, `~1.1 MiB` on 64-bit; trimmed to `64` on `trim_unused` and drained to `0 B` on
/// idle `rest()`).
pub(super) const MAX_EL_COLD_SLOT_POOL_LEN: usize = 4_096;

/// Maximum recycled `Rc<ElRare>` allocations retained in TLS (`~1,136 B` payload + `16 B` `Rc`
/// header + `8 B` `Vec` slot, `<= 640 KiB` on 64-bit; drained to `0 B` on idle `rest()`).
pub(super) const MAX_EL_RARE_POOL_LEN: usize = 512;

const PRESET_TRANSITION_MASK: u8 = 0b0011;
const PRESET_INSTANT_FRAME: u8 = 1 << 2;
const PRESET_INSTANT_OPACITY: u8 = 1 << 3;
/// Non-empty combinations of `(transition_preset: 0..=3) × instant_frame × instant_opacity`.
const SHARED_PRESET_COUNT: usize = 15;

pub(super) struct SharedTransitionCache {
    pub(super) slots: [Option<Rc<ElColdSlotInner>>; SHARED_PRESET_COUNT],
    hook_registered: bool,
}

impl SharedTransitionCache {
    const fn new() -> Self {
        Self { slots: [const { None }; SHARED_PRESET_COUNT], hook_registered: false }
    }
}

rune_core::tls::thread_local! {
    pub(super) static EL_COLD_POOL: RefCell<ColdRcPool<ElCold>> =
        const { RefCell::new(ColdRcPool::new(&COLD_POOL_GAUGE)) };
    pub(super) static EL_COLD_SLOT_POOL: RefCell<ColdRcPool<ElColdSlotInner>> =
        const { RefCell::new(ColdRcPool::new(&COLD_POOL_GAUGE)) };
    pub(super) static EL_RARE_POOL: RefCell<ColdRcPool<ElRare>> =
        const { RefCell::new(ColdRcPool::new(&COLD_POOL_GAUGE)) };
    pub(super) static SHARED_TRANSITION_CACHE: RefCell<SharedTransitionCache> =
        const { RefCell::new(SharedTransitionCache::new()) };
}

#[inline]
const fn effect_eq_bits(a: &Effect, b: &Effect) -> bool {
    let Effect {
        opacity: ao,
        scale: as_,
        anchor: Vec2 { x: aax, y: aay },
        offset: Vec2 { x: aox, y: aoy },
        offset_fraction: Vec2 { x: afx, y: afy },
        blur: ab,
        reveal: ar,
        small_scale: ass,
        draw: ad,
        opacity_window: (aw0, aw1),
    } = *a;
    let Effect {
        opacity: bo,
        scale: bs,
        anchor: Vec2 { x: bax, y: bay },
        offset: Vec2 { x: box_, y: boy },
        offset_fraction: Vec2 { x: bfx, y: bfy },
        blur: bb,
        reveal: br,
        small_scale: bss,
        draw: bd,
        opacity_window: (bw0, bw1),
    } = *b;
    let reveal_eq = match (ar, br) {
        (None, None) => true,
        (Some(Reveal { edge: ae, feather: af }), Some(Reveal { edge: be, feather: bf })) => {
            (ae as u8) == (be as u8) && af.to_bits() == bf.to_bits()
        }
        _ => false,
    };
    ao.to_bits() == bo.to_bits()
        && as_.to_bits() == bs.to_bits()
        && aax.to_bits() == bax.to_bits()
        && aay.to_bits() == bay.to_bits()
        && aox.to_bits() == box_.to_bits()
        && aoy.to_bits() == boy.to_bits()
        && afx.to_bits() == bfx.to_bits()
        && afy.to_bits() == bfy.to_bits()
        && ab.to_bits() == bb.to_bits()
        && reveal_eq
        && ass == bss
        && ad.to_bits() == bd.to_bits()
        && aw0.to_bits() == bw0.to_bits()
        && aw1.to_bits() == bw1.to_bits()
}

pub(super) fn clear_shared_transition_slots() {
    let drained = SHARED_TRANSITION_CACHE
        .try_with(|cell| {
            let mut cache = cell.try_borrow_mut().ok()?;
            Some(std::mem::take(&mut cache.slots))
        })
        .ok()
        .flatten();
    if let Some(slots) = drained {
        // Discard `ElRare` directly so rest-hook registration order cannot re-populate `EL_RARE_POOL`.
        for mut rc in slots.into_iter().flatten() {
            if let Some(ElColdSlotInner::Cold(c)) = Rc::get_mut(&mut rc) {
                c.rare.discard();
            }
        }
    }
}

#[cold]
#[inline(never)]
fn register_shared_transition_hook_cold() {
    rune_core::rest_hooks::register_thread_rest_hook(clear_shared_transition_slots);
    rune_core::rest_hooks::register_thread_trim_hook(clear_shared_transition_slots);
}

#[cold]
#[inline(never)]
fn build_shared_preset_slot(key: u8) -> Rc<ElColdSlotInner> {
    debug_assert!((1..=SHARED_PRESET_COUNT as u8).contains(&key));
    let mut cold = ElCold::empty_ref().clone();
    cold.rare.transition = match key & PRESET_TRANSITION_MASK {
        1 => Some(Box::new(Transition::none())),
        2 => Some(Box::new(Transition::identity())),
        3 => Some(Box::new(Transition::opacity())),
        _ => None,
    };
    if key & PRESET_INSTANT_FRAME != 0 {
        cold.rare.frame_motion = Some(Box::new(Anim::INSTANT));
    }
    if key & PRESET_INSTANT_OPACITY != 0 {
        cold.rare.opacity_motion = Some(Box::new(Anim::INSTANT));
    }
    Rc::new(ElColdSlotInner::Cold(cold))
}

fn shared_preset_slot(key: u8) -> Option<Rc<ElColdSlotInner>> {
    let idx = usize::from(key.checked_sub(1)?);
    if idx >= SHARED_PRESET_COUNT {
        return None;
    }
    let existing = SHARED_TRANSITION_CACHE
        .try_with(|cell| cell.try_borrow().ok()?.slots[idx].as_ref().map(Rc::clone))
        .ok()
        .flatten();
    if existing.is_some() {
        return existing;
    }
    let built = build_shared_preset_slot(key);
    let mut need_hook = false;
    let mut installed = None;
    SHARED_TRANSITION_CACHE
        .try_with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut() {
                if !cache.hook_registered {
                    cache.hook_registered = true;
                    need_hook = true;
                }
                let entry = cache.slots[idx].get_or_insert_with(|| Rc::clone(&built));
                installed = Some(Rc::clone(entry));
            }
        })
        .ok();
    if need_hook {
        register_shared_transition_hook_cold();
    }
    installed
}

fn shared_preset_key_of_slot(rc: &Rc<ElColdSlotInner>) -> Option<u8> {
    if matches!(rc.as_ref(), ElColdSlotInner::Memo(_)) {
        return None;
    }
    SHARED_TRANSITION_CACHE
        .try_with(|cell| {
            cell.try_borrow().ok()?.slots.iter().enumerate().find_map(|(i, s)| {
                s.as_ref().is_some_and(|e| Rc::ptr_eq(e, rc)).then_some((i + 1) as u8)
            })
        })
        .ok()
        .flatten()
}

#[inline]
fn shared_instant_motion_only(rc: &Rc<ElColdSlotInner>) -> Option<(bool, bool)> {
    const KEYS: [u8; 3] = [
        PRESET_INSTANT_FRAME,
        PRESET_INSTANT_OPACITY,
        PRESET_INSTANT_FRAME | PRESET_INSTANT_OPACITY,
    ];
    SHARED_TRANSITION_CACHE
        .try_with(|cell| {
            let cache = cell.try_borrow().ok()?;
            KEYS.into_iter().find_map(|k| {
                cache.slots[usize::from(k - 1)]
                    .as_ref()
                    .is_some_and(|e| Rc::ptr_eq(e, rc))
                    .then_some((k & PRESET_INSTANT_FRAME != 0, k & PRESET_INSTANT_OPACITY != 0))
            })
        })
        .ok()
        .flatten()
}

fn shared_preset_key_of_rare(rare: &Cold<ElRare>) -> Option<u8> {
    SHARED_TRANSITION_CACHE
        .try_with(|cell| {
            cell.try_borrow().ok()?.slots.iter().enumerate().find_map(|(i, s)| {
                matches!(
                    s.as_deref(),
                    Some(ElColdSlotInner::Cold(c)) if Cold::ptr_eq(&c.rare, rare)
                )
                .then_some((i + 1) as u8)
            })
        })
        .ok()
        .flatten()
}

pub(super) fn clear_el_cold_pool() {
    clear_cold_rc_pool(&EL_COLD_POOL);
}

fn trim_el_cold_pool() {
    trim_cold_rc_pool(&EL_COLD_POOL);
}

pub(super) fn clear_el_cold_slot_pool() {
    clear_cold_rc_pool(&EL_COLD_SLOT_POOL);
}

fn trim_el_cold_slot_pool() {
    trim_cold_rc_pool(&EL_COLD_SLOT_POOL);
}

pub(super) fn clear_el_rare_pool() {
    clear_cold_rc_pool(&EL_RARE_POOL);
}

fn trim_el_rare_pool() {
    trim_cold_rc_pool(&EL_RARE_POOL);
}

impl ElRare {
    #[inline]
    fn is_secure(&self) -> bool {
        self.portal.as_deref().and_then(|p| p.meta.as_ref()).is_some_and(crate::el::PortalMeta::owner_in_secure)
    }
}

impl ElCold {
    #[inline]
    pub(super) fn is_secure(&self) -> bool {
        self.a11y.secure
            || self.input.as_deref().is_some_and(|i| i.secure || i.edit.is_secure())
            || self.rare.get().is_some_and(ElRare::is_secure)
    }

    /// Drops uniquely-owned pooled child tiers directly without parking them into TLS pools.
    #[inline]
    pub(crate) fn discard_secure_tiers(&mut self) {
        self.rare.discard();
        self.focus.discard();
        if let Some(more) = self.a11y.more.take() {
            more.discard();
        }
    }
}

#[cold]
#[inline(never)]
fn alloc_el_cold_slot_miss() -> Rc<ElColdSlotInner> {
    Rc::new(ElColdSlotInner::Cold(ElCold::empty_ref().clone()))
}

#[inline]
pub(super) fn alloc_el_cold_slot_rc() -> Rc<ElColdSlotInner> {
    pop_cold_rc(&EL_COLD_SLOT_POOL).unwrap_or_else(alloc_el_cold_slot_miss)
}

#[inline]
pub(super) fn alloc_el_cold_slot_with(cold: ElCold) -> Rc<ElColdSlotInner> {
    let mut rc = alloc_el_cold_slot_rc();
    if let Some(ElColdSlotInner::Cold(slot)) = Rc::get_mut(&mut rc) {
        *slot = cold;
        return rc;
    }
    Rc::new(ElColdSlotInner::Cold(cold))
}

#[inline]
pub(super) fn park_el_cold_slot_rc(rc: Rc<ElColdSlotInner>) {
    park_cold_rc(
        &EL_COLD_SLOT_POOL,
        rc,
        MAX_EL_COLD_SLOT_POOL_LEN,
        clear_el_cold_slot_pool,
        trim_el_cold_slot_pool,
    );
}

pub(super) fn recycle_el_cold_slot_rc(mut rc: Rc<ElColdSlotInner>) {
    let Some(ElColdSlotInner::Cold(slot)) = Rc::get_mut(&mut rc) else {
        return;
    };
    if slot.is_secure() {
        slot.discard_secure_tiers();
        return;
    }
    *slot = ElCold::empty_ref().clone();
    park_el_cold_slot_rc(rc);
}
#[cold]
#[inline(never)]
fn alloc_el_cold_miss() -> Rc<ElCold> {
    Rc::new(ElCold::empty_ref().clone())
}

#[cold]
#[inline(never)]
fn alloc_el_rare_miss() -> Rc<ElRare> {
    Rc::new(ElRare::empty_ref().clone())
}

impl Empty for ElCold {
    const EMPTY: &'static Self = &ElCold {
        rare: Cold::NONE,
        focus: Cold::NONE,
        memo: None,
        input: None,
        a11y: A11y::EMPTY,
        label: None,
        help: None,
        trace_name: None,
        trace_namespace: None,
        time_scale: 1.0,
        scroll: None,
        scroll_axes: ScrollAxes::Y,
        help_cut: false,
        help_open: false,
        help_side: None,
        selection_enabled: None,
        trailing_space_on_double_click: None,
        freeze_while_selected: None,
    };

    const RECYCLES: bool = true;

    #[inline(never)]
    fn empty_ref() -> &'static Self {
        Self::EMPTY
    }

    #[inline]
    fn alloc_cold_rc() -> Rc<Self> {
        pop_cold_rc(&EL_COLD_POOL).unwrap_or_else(alloc_el_cold_miss)
    }

    fn recycle_cold_rc(mut rc: Rc<Self>) {
        let Some(slot) = Rc::get_mut(&mut rc) else {
            return;
        };
        if slot.is_secure() {
            slot.discard_secure_tiers();
            return;
        }
        *slot = Self::empty_ref().clone();
        park_cold_rc(
            &EL_COLD_POOL,
            rc,
            MAX_EL_COLD_POOL_LEN,
            clear_el_cold_pool,
            trim_el_cold_pool,
        );
    }

    #[inline(never)]
    fn drop_cold_rc(rc: Rc<Self>) {
        if Rc::strong_count(&rc) == 1 && Rc::weak_count(&rc) == 0 {
            Self::recycle_cold_rc(rc);
        }
    }

    #[cold]
    #[inline(never)]
    fn make_mut_slow(rc: &mut Rc<Self>) -> &mut Self {
        Rc::make_mut(rc)
    }
}

impl Empty for ElRare {
    const EMPTY: &'static Self = &ElRare {
        looping: None, loop_times: None, transition: None, motion: None,
        ride_bottom: None, role: "group", live: Vec::new(), above: None, above_boundary: None,
        portal: None, span_y_of: None, frame_motion: None, opacity_motion: None, lead: None,
        animated_changes: false, unmirrored: false, lang: None, text_wrap: None, font_synthesis: None, calibrate_baseline: None, width_leads: false, instant_entrances: false, mount_whole: false, modal_exempt: false, contents: false, option_as_alt: OptionAsAlt::None,
        ime_purpose: ImePurpose::Normal, private_input: false, window_drag_cold: WindowDrag::None, transition_motion: None,
        transition_opacity_motion: None, enter_in_instant: false, opacity_in_unprompted: false, matched: None,
        matched_motion: None, wheel_scrolls: None, stick_bottom_stop: None, maintain_visible: None, scroll_snap: None, scroll_physics: None, key_scroll: None, focus_reveal: None,
        on_path: None, sticky: None,
        scroll_edges: ScrollEdges {
            fade: 0.0, fade_style: crate::el::FadeStyle::SMOOTH, margin: 0.0,
            anchor: 0, no_anchor: false, resize_proportion: false, x_wheel: false,
            drag_auto_scroll: None,
            overscroll_x: crate::el::OverscrollBehavior::Auto,
            overscroll_y: crate::el::OverscrollBehavior::Auto,
            keyboard_dismiss: crate::el::KeyboardDismissMode::None,
            always_bounce: 0,
        },
        growth: None, virtual_estimate: None, virtual_axis: None, virtual_grid: None,
        virtual_grid_full_rows: None,
        virtual_rows: None, virtual_rows_version: None, virtual_rows_prefix_version: None, virtual_rows_append_only: false,
        virtual_selection_skip_eager: false, virtual_overscan: None, virtual_keep_mounted_up_to: 0, virtual_initial_quiet_prefix: 0, virtual_fill: crate::el::VirtualFill::Budgeted, virtual_row_heights: None,
        virtual_row_heights_version: None, virtual_row_estimates: None,
        virtual_row_estimates_version: None, virtual_row_set_pos: None, virtual_row_labels: None,
        virtual_sticky_headers: None, virtual_visible_inset: None, virtual_items: None, retained: None,
        expanded_memo: None, memo_identity: None, virtual_flat: VirtualFlat::None, glide: None,
        help_icons: Vec::new(), help_cut_target: None, help_cut_rest: 0, help_delay: None,
        help_anchor: None, large_content: None, material: None, native_view: None, aspect_fit: 0.0, list_disc: None,
        data: Vec::new(),
        #[cfg(debug_assertions)]
        scroll_source: None,
        #[cfg(debug_assertions)]
        virtual_source: None,
        #[cfg(debug_assertions)]
        virtual_append_source: None,
        #[cfg(debug_assertions)]
        virtual_items_source: None,
    };

    const RECYCLES: bool = true;

    #[inline(never)]
    fn empty_ref() -> &'static Self {
        Self::EMPTY
    }

    #[inline]
    fn alloc_cold_rc() -> Rc<Self> {
        pop_cold_rc(&EL_RARE_POOL).unwrap_or_else(alloc_el_rare_miss)
    }

    fn recycle_cold_rc(mut rc: Rc<Self>) {
        let Some(slot) = Rc::get_mut(&mut rc) else {
            return;
        };
        if slot.is_secure() {
            return;
        }
        // Reset strictly outside any TLS borrow so nested `Drop`s (portals, memos, `data`)
        // cannot re-enter `EL_RARE_POOL`.
        *slot = Self::empty_ref().clone();
        park_cold_rc(
            &EL_RARE_POOL,
            rc,
            MAX_EL_RARE_POOL_LEN,
            clear_el_rare_pool,
            trim_el_rare_pool,
        );
    }

    #[inline(never)]
    fn drop_cold_rc(rc: Rc<Self>) {
        if Rc::strong_count(&rc) == 1 && Rc::weak_count(&rc) == 0 {
            Self::recycle_cold_rc(rc);
        }
    }

    #[cold]
    #[inline(never)]
    fn make_mut_slow(rc: &mut Rc<Self>) -> &mut Self {
        Rc::make_mut(rc)
    }
}

#[inline]
pub(super) fn make_cold_mut(rc: &mut Rc<ElColdSlotInner>) -> &mut ElCold {
    if Rc::get_mut(rc).is_none() {
        let ElColdSlotInner::Cold(c) = rc.as_ref() else {
            unreachable!("make_cold_mut called on Memo");
        };
        *rc = alloc_el_cold_slot_with(c.clone());
    }
    match Rc::get_mut(rc) {
        Some(ElColdSlotInner::Cold(c)) => c,
        _ => unreachable!("make_cold_mut called on Memo"),
    }
}

impl ElColdSlot {
    /// Bit-exact equality for [`Transition`], matching `rune-motion`'s `TransitionKey` so signed
    /// zero (`-0.0` vs `0.0`) and `NaN` payloads never collapse into canonical presets or skip
    /// overwrites. Every field is destructured exhaustively so new fields cannot be skipped.
    #[inline]
    #[doc(hidden)] pub const fn transition_eq_bits(a: &Transition, b: &Transition) -> bool {
        let Transition {
            insertion: ai,
            removal: ar,
            pop_layout: ap,
            springs: SpringPair {
                enter: Spring { duration: aed, bounce: aeb },
                exit: Spring { duration: axd, bounce: axb },
            },
        } = *a;
        let Transition {
            insertion: bi,
            removal: br,
            pop_layout: bp,
            springs: SpringPair {
                enter: Spring { duration: bed, bounce: beb },
                exit: Spring { duration: bxd, bounce: bxb },
            },
        } = *b;
        effect_eq_bits(&ai, &bi)
            && effect_eq_bits(&ar, &br)
            && ap == bp
            && aed.to_bits() == bed.to_bits()
            && aeb.to_bits() == beb.to_bits()
            && axd.to_bits() == bxd.to_bits()
            && axb.to_bits() == bxb.to_bits()
    }

    /// Returns `1` (`none`), `2` (`identity`), `3` (`opacity`), or `0` (custom) using bit-exact
    /// [`Self::transition_eq_bits`] comparison.
    #[inline]
    #[doc(hidden)] pub fn transition_preset_tag(t: &Transition) -> u8 {
        if Self::transition_eq_bits(t, &Transition::none()) {
            1
        } else if Self::transition_eq_bits(t, &Transition::identity()) {
            2
        } else if Self::transition_eq_bits(t, &Transition::opacity()) {
            3
        } else {
            0
        }
    }

    /// Bit-exact equality against [`Anim::INSTANT`], preserving signed zero (`-0.0`), `NaN`, and
    /// any non-default `blend`, `velocity`, `token`, `preserve_reduced_easing`, or `rest_within`
    /// on the boxed heap path. Every field is destructured exhaustively so new fields fail to
    /// compile until handled.
    #[inline]
    #[doc(hidden)] pub const fn anim_eq_instant_bits(a: &Anim) -> bool {
        let Anim {
            curve,
            delay,
            blend,
            velocity,
            token,
            preserve_reduced_easing,
            rest_within,
        } = *a;
        matches!(curve, Curve::Instant)
            && delay.to_bits() == 0.0f32.to_bits()
            && matches!(blend, Blend::Auto)
            && matches!(velocity, Velocity::Inherit)
            && token == 0
            && !preserve_reduced_easing
            && rest_within.is_none()
    }

    /// Returns `Some((instant_frame, instant_opacity))` when this slot holds either nothing or a
    /// cached per-thread singleton containing only instant `frame_motion` / `opacity_motion` (no
    /// `transition`, no other `ElCold`/`ElRare` fields, and no `Memo`). Returns `None` otherwise
    /// (including `Memo` or after the TLS cache was trimmed/drained).
    #[inline(always)]
    #[doc(hidden)] pub fn plain_instant_motion(&self) -> Option<(bool, bool)> {
        let Some(rc) = self.0.as_ref() else {
            return Some((false, false));
        };
        if matches!(rc.as_ref(), ElColdSlotInner::Memo(_)) {
            return None;
        }
        shared_instant_motion_only(rc)
    }

    /// Stores `t`, sharing a per-thread singleton slot/rare payload for the zero-argument presets
    /// (`Transition::none`, `Transition::identity`, `Transition::opacity`) combined with instant
    /// `frame_motion` / `opacity_motion`, so repeated builders allocate `0 B` after warmup while
    /// preserving exact `ElCold`/`ElRare` visibility.
    #[inline]
    #[doc(hidden)] pub fn set_transition(&mut self, t: Transition) {
        if self
            .rare_get()
            .and_then(|r| r.transition.as_deref())
            .is_some_and(|cur| Self::transition_eq_bits(cur, &t))
        {
            return;
        }
        let tag = Self::transition_preset_tag(&t);
        if tag != 0 && self.set_shared_preset(PRESET_TRANSITION_MASK, tag) {
            return;
        }
        self.get_mut().transition = Some(Box::new(t));
    }

    /// Stores `a` as `El::frame_motion`, sharing a per-thread singleton slot/rare payload when
    /// `a` is bit-identical to [`Anim::INSTANT`] (including `Anim::from(Spring::NONE)`).
    #[inline]
    #[doc(hidden)] pub fn set_frame_motion(&mut self, a: Anim) {
        if Self::anim_eq_instant_bits(&a) {
            if self
                .rare_get()
                .and_then(|r| r.frame_motion.as_deref())
                .is_some_and(Self::anim_eq_instant_bits)
            {
                return;
            }
            if self.set_shared_preset(0, PRESET_INSTANT_FRAME) {
                return;
            }
        }
        self.get_mut().frame_motion = Some(Box::new(a));
    }

    /// Stores `a` as `El::opacity_motion`, sharing a per-thread singleton slot/rare payload when
    /// `a` is bit-identical to [`Anim::INSTANT`] (including `Anim::from(Spring::NONE)`).
    #[inline]
    #[doc(hidden)] pub fn set_opacity_motion(&mut self, a: Anim) {
        if Self::anim_eq_instant_bits(&a) {
            if self
                .rare_get()
                .and_then(|r| r.opacity_motion.as_deref())
                .is_some_and(Self::anim_eq_instant_bits)
            {
                return;
            }
            if self.set_shared_preset(0, PRESET_INSTANT_OPACITY) {
                return;
            }
        }
        self.get_mut().opacity_motion = Some(Box::new(a));
    }

    #[inline(never)]
    fn set_shared_preset(&mut self, clear_mask: u8, set_bits: u8) -> bool {
        let slot_key = match self.0.as_ref() {
            None => Some(0),
            Some(rc) => shared_preset_key_of_slot(rc),
        };
        if let Some(cur_key) = slot_key {
            let new_key = (cur_key & !clear_mask) | set_bits;
            if let Some(shared) = shared_preset_slot(new_key) {
                self.0 = Some(shared);
                return true;
            }
            return false;
        }
        let c = self.get_mut();
        let rare_key = if c.rare.is_empty() {
            Some(0)
        } else {
            shared_preset_key_of_rare(&c.rare)
        };
        if let Some(cur_key) = rare_key {
            let new_key = (cur_key & !clear_mask) | set_bits;
            if let Some(shared) = shared_preset_slot(new_key)
                && let ElColdSlotInner::Cold(sc) = shared.as_ref()
            {
                c.rare = sc.rare.clone();
                return true;
            }
        }
        false
    }
}
