//! Non-generic view assembly, live-slide synchronization, focus synchronization, and unmanaged
//! drag handling for [`NavigationStack`](super::NavigationStack).

use std::rc::Rc;

use rune::machine::Attempt;
use rune::{
    Anim, Direction, Drag, DragHandler, El, KeyEvent, KeyHandler, LiveRegion, Phase, Spring, StateAccess, SwipeEdge,
    Transition, Tx, TxHandler, col, el, row, text,
};

use super::live::{
    FocusSync, LiveSlide, UnmanagedSwipe, build_scrim, drag_travel, resolve_drag_width, update_unmanaged,
};
use super::{
    NAV_BAR_HEIGHT, NavigationDirection, NavigationKeyAction, NavigationPage, NavigationSizing, NavigationSwipeConfig,
    decode_navigation_key, page_offsets,
};
use crate::{Button, ButtonVariant, ControlSize, Kit, glyphs, nonblank};

const BAR_PAD_X: f32 = 8.0;
const TITLE_CLEARANCE_X: f32 = 88.0;
const DEFAULT_STACK_LABEL: &str = "Navigation";

#[derive(Clone, Copy)]
pub(super) enum NavPhaseInfo {
    Idle,
    Pushing { attempt: Attempt },
    Popping { velocity: f32, attempt: Attempt },
    Swiping { progress: f32, width: f32 },
    CancellingSwipe { velocity: f32, attempt: Attempt },
}

pub(super) struct NavSpec {
    pub(super) key: String,
    pub(super) sizing: NavigationSizing,
    pub(super) safe_area: [f32; 4],
    pub(super) pad_bottom_safe_area: bool,
    pub(super) direction: Direction,
    pub(super) label: Option<String>,
    pub(super) default_back_label: String,
    pub(super) bar_height: Option<f32>,
    pub(super) edge_swipe: bool,
    pub(super) swipe_edge: Option<SwipeEdge>,
    pub(super) pointer_edge_swipe: bool,
    pub(super) escape_pops: bool,
    pub(super) motion: Option<Spring>,
}

#[derive(Clone, Copy)]
pub(super) struct NavStateSnapshot {
    pub(super) reduced: bool,
    pub(super) cfg: NavigationSwipeConfig,
    pub(super) can_pop: bool,
    pub(super) phase: NavPhaseInfo,
    pub(super) focus_gen: u64,
    pub(super) depth: usize,
    pub(super) last_direction: Option<NavigationDirection>,
    pub(super) tx_nav_focus: Option<bool>,
    pub(super) due: Option<f64>,
}

pub(super) struct NavPages {
    pub(super) entries: Vec<NavigationPage>,
    pub(super) departing: Option<NavigationPage>,
}

pub(super) struct NavHandlers {
    pub(super) slot: Rc<LiveSlide>,
    pub(super) back: Option<TxHandler>,
    pub(super) drag: Option<DragHandler>,
}

struct LiveTargets<'a> {
    active: &'a str,
    underlay: Option<&'a str>,
    departing: Option<&'a str>,
    covered: &'a [String],
    active_is_new: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LayerKind {
    Covered,
    Underlay,
    Active,
    Departing,
}

struct PageLayerOpts<'a> {
    slot_key: &'a str,
    kind: LayerKind,
    show_back: bool,
    rtl: bool,
    back_handler: Option<TxHandler>,
}

#[inline(never)]
pub(super) fn build_stack(
    spec: NavSpec,
    snap: NavStateSnapshot,
    pages: NavPages,
    handlers: NavHandlers,
    k: &Kit,
) -> El {
    let rtl = spec.direction == Direction::Rtl;
    let reduced = snap.reduced;
    let cfg = snap.cfg;
    let can_pop = snap.can_pop;
    let slide_anim: Anim = if reduced { Anim::INSTANT } else { spec.motion.unwrap_or(k.motion.disclosure).into() };
    let slot = handlers.slot;
    let measured_w = slot.width.get();

    let len = pages.entries.len();
    if len == 0 {
        return el();
    }
    let (entry_slot_keys, dep_slot_key) = {
        let entry_page_keys: Vec<&str> = pages.entries.iter().map(|p| p.key.as_str()).collect();
        slot.resolve_slots(&spec.key, &entry_page_keys, pages.departing.as_ref().map(|p| p.key.as_str()))
    };
    let mut rendered: Vec<(String, NavigationPage)> = entry_slot_keys.into_iter().zip(pages.entries).collect();
    let departing = dep_slot_key.zip(pages.departing);

    let has_visible_underlay = len >= 2
        && match snap.phase {
            NavPhaseInfo::Pushing { .. } | NavPhaseInfo::CancellingSwipe { .. } => !reduced,
            NavPhaseInfo::Swiping { .. } => true,
            NavPhaseInfo::Idle | NavPhaseInfo::Popping { .. } => false,
        };
    let covered_end = if has_visible_underlay { len - 2 } else { len - 1 };
    let active_key = rendered[len - 1].0.as_str();
    let prev_key = (len >= 2).then(|| rendered[len - 2].0.as_str());
    let covered_keys: Vec<String> = rendered[..covered_end].iter().map(|(key, _)| key.clone()).collect();
    let mut mounted_keys: Vec<String> = rendered.iter().map(|(key, _)| key.clone()).collect();
    if let Some((dep_key, _)) = &departing {
        mounted_keys.push(dep_key.clone());
    }
    let active_is_new = slot.prepare_pages(&mounted_keys, active_key, prev_key, &covered_keys);

    let targets = LiveTargets {
        active: active_key,
        underlay: if has_visible_underlay { prev_key } else { None },
        departing: departing.as_ref().map(|(key, _)| key.as_str()),
        covered: &covered_keys,
        active_is_new,
    };
    sync_live(&slot, &targets, &snap, measured_w, rtl);

    let fit_content = spec.sizing == NavigationSizing::FitContent;
    let active_bg = rendered[len - 1].1.background.unwrap_or(k.c.page);
    let focus_sync = plan_focus_sync(&spec.key, &snap, &slot, &rendered[len - 1].0, &rendered[len - 1].1);

    let bind_offset = |node: El, slot_key: &str| -> El {
        let live = slot.page_live(slot_key);
        if reduced { node.live_offset(&live) } else { node.live_offset(live.smooth_with(slide_anim)) }
    };

    let Some((active_slot_key, active_page)) = rendered.pop() else {
        return el();
    };
    let underlay_entry = has_visible_underlay.then(|| rendered.pop()).flatten();

    let mut layers = Vec::with_capacity(len + 4);
    for (slot_key, page) in rendered {
        let covered = build_page_layer(
            &spec,
            k,
            page,
            PageLayerOpts {
                slot_key: &slot_key,
                kind: LayerKind::Covered,
                show_back: false,
                rtl,
                back_handler: None,
            },
        )
        .hidden(true)
        .inert()
        .a11y_hidden()
        .transition(Transition::none());
        layers.push(bind_offset(covered, &slot_key));
    }

    if let Some((underlay_key, underlay_page)) = underlay_entry {
        let under = build_page_layer(
            &spec,
            k,
            underlay_page,
            PageLayerOpts {
                slot_key: &underlay_key,
                kind: LayerKind::Underlay,
                show_back: len > 2,
                rtl,
                back_handler: None,
            },
        )
        .inert()
        .a11y_hidden()
        .transition(Transition::none());
        layers.push(bind_offset(under, &underlay_key));
        layers.push(build_scrim(&spec.key, k, &slot, slide_anim));
    }

    let mut front = build_page_layer(
        &spec,
        k,
        active_page,
        PageLayerOpts {
            slot_key: &active_slot_key,
            kind: LayerKind::Active,
            show_back: can_pop,
            rtl,
            back_handler: handlers.back.clone(),
        },
    )
    .transition(Transition::none());
    if has_visible_underlay {
        front = crate::shadows(k, front, &k.elevation.floating);
    }
    if !reduced
        && let NavPhaseInfo::Pushing { attempt } = snap.phase
        && slot.has_pending_push(&active_slot_key, attempt)
    {
        let push_slot = Rc::clone(&slot);
        let push_key = active_slot_key.clone();
        front = front.on_layout_any(move |_, tx| {
            push_slot.release_pending_push(&push_key, attempt);
            tx.live_only();
        });
    }
    layers.push(bind_offset(front, &active_slot_key));

    if let Some((departing_key, departing_page)) = departing {
        layers.push(build_scrim(&spec.key, k, &slot, slide_anim));
        let departing_el = crate::shadows(
            k,
            build_page_layer(
                &spec,
                k,
                departing_page,
                PageLayerOpts {
                    slot_key: &departing_key,
                    kind: LayerKind::Departing,
                    show_back: true,
                    rtl,
                    back_handler: None,
                },
            ),
            &k.elevation.floating,
        )
        .inert()
        .a11y_hidden()
        .transition(Transition::none());
        layers.push(bind_offset(departing_el, &departing_key));
    }
    if let Some(sentinel) = focus_sync {
        layers.push(sentinel);
    }

    if spec.pointer_edge_swipe
        && let Some(handler) = handlers.drag.clone()
    {
        let strip_w = cfg.edge_width + if rtl { spec.safe_area[1] } else { spec.safe_area[3] };
        // Pin to logical start; Rune's RTL layout pass mirrors it to the physical right edge.
        let strip = el().pin(Some(0.0), Some(0.0), None, Some(0.0));
        layers.push(
            strip
                .key([spec.key.as_str(), "-edge-strip"].concat())
                .w(strip_w.max(1.0))
                .touch_drag_axis(true)
                .on_drag_handler(handler)
                .a11y_hidden(),
        );
    }

    let width_slot = Rc::clone(&slot);
    let stack_label = spec.label.unwrap_or_else(|| DEFAULT_STACK_LABEL.to_owned());
    let mut root = if fit_content {
        let mut r = col()
            .key(spec.key)
            .role("navigation")
            .label(stack_label)
            .dir(spec.direction)
            .w_full()
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .fill(active_bg)
            .clip_soft(0.0);
        if reduced {
            r = r.frame_motion(Anim::INSTANT);
        } else if let Some(spring) = spec.motion {
            r = r.frame_motion(spring);
        }
        r
    } else {
        el().key(spec.key)
            .role("navigation")
            .label(stack_label)
            .dir(spec.direction)
            .w_full()
            .h_full()
            .min_w(0.0)
            .min_h(0.0)
            .clip_soft(0.0)
    }
    .on_layout_any(move |rect, tx| {
        if rect[2].is_finite() && rect[2] > 0.0 {
            let prev = width_slot.width.replace(rect[2]);
            if (prev - rect[2]).abs() > 0.5 && !reduced && !width_slot.drag_active.get() {
                let park_x = page_offsets(0.0, rect[2], cfg, rtl).underlay_x;
                width_slot.snap_covered_pages(park_x);
            }
        }
        tx.live_only();
    })
    .children(layers);

    if can_pop {
        if spec.edge_swipe
            && let Some(handler) = handlers.drag
        {
            let edge = spec.swipe_edge.unwrap_or(if rtl { SwipeEdge::Right } else { SwipeEdge::Left });
            root = root.on_edge_drag_handler(edge, cfg.edge_width, handler);
        }
        if let Some(back) = handlers.back {
            if spec.escape_pops {
                root = root.on_escape_handler(back.clone());
            }
            root = root.on_key_handler(KeyHandler::from_erased(move |state, ev: &KeyEvent, tx| {
                if decode_navigation_key(ev) == Some(NavigationKeyAction::Back) {
                    back.call(state, tx);
                    return true;
                }
                false
            }));
        }
    }
    root
}

#[inline(never)]
pub(super) fn make_unmanaged_drag_handler(
    on_back: TxHandler,
    slot: &Rc<LiveSlide>,
    stack_dir: Direction,
    fallback_cfg: NavigationSwipeConfig,
) -> DragHandler {
    let slot = Rc::clone(slot);
    DragHandler::from_erased(move |state: StateAccess<'_>, d: &mut Drag, tx: &mut Tx| {
        let rtl = d.direction() == Direction::Rtl || stack_dir == Direction::Rtl;
        let width = resolve_drag_width(&slot, d);
        let travel = drag_travel(d, rtl).clamp(0.0, width);
        let now = tx.clock();
        let cfg = fallback_cfg.sanitized();
        match d.phase {
            Phase::Down => {
                slot.drag_active.set(true);
                *slot.unmanaged_swipe.borrow_mut() = Some(UnmanagedSwipe {
                    offset: 0.0,
                    width,
                    velocity: 0.0,
                    last_move_time: now,
                    last_time: now,
                    has_velocity: false,
                });
                slot.snap_active_pair(page_offsets(0.0, width, cfg, rtl));
                tx.live_only();
            }
            Phase::Move => {
                let mut guard = slot.unmanaged_swipe.borrow_mut();
                let Some(sw) = guard.as_mut() else {
                    tx.live_only();
                    return;
                };
                update_unmanaged(sw, travel, width, now);
                slot.snap_active_pair(page_offsets((sw.offset / sw.width).clamp(0.0, 1.0), sw.width, cfg, rtl));
                tx.live_only();
            }
            Phase::Up => {
                slot.drag_active.set(false);
                let Some(mut sw) = slot.unmanaged_swipe.borrow_mut().take() else {
                    tx.live_only();
                    return;
                };
                if !d.cancelled() {
                    update_unmanaged(&mut sw, travel, width, now);
                }
                let progress = (sw.offset / sw.width).clamp(0.0, 1.0);
                let vel = if now - sw.last_move_time > 0.12 { 0.0 } else { sw.velocity };
                slot.snap_active_to_rest();
                if !d.cancelled() && cfg.should_commit(progress, vel) {
                    on_back.call(state, tx);
                } else {
                    tx.live_only();
                }
            }
        }
    })
}

fn plan_focus_sync(
    stack_key: &str,
    snap: &NavStateSnapshot,
    slot: &Rc<LiveSlide>,
    active_slot_key: &str,
    active_page: &NavigationPage,
) -> Option<El> {
    let focus_gen = snap.focus_gen;
    let depth = snap.depth;
    let is_pop = snap.last_direction == Some(NavigationDirection::Pop);
    let popped_return = {
        let mut returns = slot.focus_returns.borrow_mut();
        let drained = if returns.len() > depth { returns.drain(depth..).next().flatten() } else { None };
        if returns.len() < depth {
            returns.resize(depth, None);
        }
        returns[depth - 1] = active_page.focus_return.clone();
        let mut pending = slot.pending_focus_return.borrow_mut();
        if !is_pop || pending.as_ref().is_some_and(|(g, _)| *g != focus_gen) {
            *pending = None;
        }
        if is_pop && let Some(key) = drained {
            *pending = Some((focus_gen, key));
        }
        pending.as_ref().map(|(_, k)| k.clone())
    };
    let needs_sync = match slot.last_focus_gen.get() {
        None => {
            slot.last_focus_gen.set(Some(focus_gen));
            false
        }
        Some(last) => last != focus_gen,
    };
    if !needs_sync {
        slot.focus_sync.set(None);
        return None;
    }
    let tx_ring = snap.tx_nav_focus;

    let active_title = nonblank(active_page.title.as_str());
    let active_scope = active_slot_key.to_owned();
    let mut candidates = Vec::with_capacity(4);
    let mut push_unique = |key: String| {
        if !candidates.contains(&key) {
            candidates.push(key);
        }
    };
    if is_pop && let Some(key) = popped_return {
        push_unique(key);
    }
    if let Some(key) = active_page.initial_focus.clone() {
        push_unique(key);
    }
    if !active_page.hide_bar && active_title.is_some() {
        push_unique([stack_key, "-title"].concat());
    }
    push_unique(active_scope.clone());

    let sync = slot.focus_sync.get().filter(|s| s.generation == focus_gen);
    let step = sync.map_or(0, |s| s.step);
    if sync.is_none() {
        slot.focus_sync.set(None);
    }
    let target = candidates.get(step).cloned();
    let prev_target = step.checked_sub(1).and_then(|i| candidates.get(i).cloned());
    let has_more = step + 1 < candidates.len();
    let due = snap.due;
    let sync_slot = Rc::clone(slot);
    Some(
        el().key(format!("{stack_key}-focus-sync-{focus_gen}-{step}"))
            .size(0.0, 0.0)
            .pin(Some(0.0), Some(0.0), None, None)
            .transition(Transition::none())
            .inert()
            .a11y_hidden()
            .on_mount_handler(TxHandler::any(move |tx: &mut Tx| {
                if sync_slot.last_focus_gen.get() == Some(focus_gen) {
                    tx.live_only();
                    return;
                }
                if step == 0 {
                    if let Some(title) = &active_title {
                        tx.announce(title.clone(), LiveRegion::Polite);
                    }
                    if let Some(due) = due {
                        tx.wake_at(due);
                    }
                }
                let ring = sync_slot
                    .focus_sync
                    .get()
                    .filter(|s| s.generation == focus_gen)
                    .map(|s| s.ring)
                    .unwrap_or_else(|| tx_ring.unwrap_or_else(|| tx.by_keys() || tx.focus_visible()));
                let landed = if step == 0 {
                    tx_ring.is_some() && tx.focus_within(&active_scope)
                } else {
                    prev_target
                        .as_deref()
                        .is_some_and(|prev| tx.focus_within(&active_scope) && tx.focus_within(prev))
                };
                if !landed && let Some(target) = &target {
                    if target == &active_scope {
                        tx.focus(target.clone(), ring);
                    } else {
                        tx.focus_in(active_scope.clone(), target.clone(), ring);
                    }
                }
                if landed || !has_more || target.is_none() {
                    sync_slot.last_focus_gen.set(Some(focus_gen));
                    sync_slot.focus_sync.set(None);
                    *sync_slot.pending_focus_return.borrow_mut() = None;
                } else {
                    sync_slot.focus_sync.set(Some(FocusSync { generation: focus_gen, step: step + 1, ring }));
                }
                tx.live_only();
            })),
    )
}

fn sync_live(slot: &LiveSlide, targets: &LiveTargets<'_>, snap: &NavStateSnapshot, measured_w: f32, rtl: bool) {
    let reduced = snap.reduced;
    let cfg = snap.cfg;
    let dir_sign = if rtl { -1.0 } else { 1.0 };
    let rest = page_offsets(0.0, measured_w, cfg, rtl);
    let park_x = if reduced || measured_w <= 0.0 { 0.0 } else { rest.underlay_x };
    match snap.phase {
        NavPhaseInfo::Idle => {
            slot.last_attempt.set(None);
            slot.clear_pending_push();
            if !slot.drag_active.get() {
                slot.snap_page(targets.active, 0.0);
                for key in targets.covered {
                    slot.snap_page(key, park_x);
                }
                slot.scrim_opacity.snap(0.0);
            }
        }
        NavPhaseInfo::Pushing { .. } | NavPhaseInfo::Popping { .. } | NavPhaseInfo::CancellingSwipe { .. }
            if reduced =>
        {
            slot.last_attempt.set(None);
            slot.clear_pending_push();
            slot.snap_page(targets.active, 0.0);
            for key in targets.covered {
                slot.snap_page(key, 0.0);
            }
            slot.scrim_opacity.snap(0.0);
        }
        NavPhaseInfo::Pushing { attempt } if slot.last_attempt.get() != Some(attempt) => {
            slot.last_attempt.set(Some(attempt));
            slot.clear_pending_push();
            for key in targets.covered {
                slot.snap_page(key, park_x);
            }
            if measured_w <= 0.0 {
                slot.snap_page(targets.active, 0.0);
                if let Some(u) = targets.underlay {
                    slot.snap_page(u, 0.0);
                }
                slot.scrim_opacity.snap(0.0);
            } else {
                if targets.active_is_new {
                    slot.snap_page(targets.active, dir_sign * measured_w);
                    slot.arm_pending_push(targets.active, attempt);
                } else {
                    slot.set_page(targets.active, 0.0);
                }
                if let Some(u) = targets.underlay {
                    slot.set_page(u, rest.underlay_x);
                }
                slot.scrim_opacity.set(rest.scrim_opacity);
            }
        }
        NavPhaseInfo::Popping { velocity, attempt } if slot.last_attempt.get() != Some(attempt) => {
            slot.last_attempt.set(Some(attempt));
            slot.clear_pending_push();
            for key in targets.covered {
                slot.snap_page(key, park_x);
            }
            if measured_w <= 0.0 {
                slot.snap_page(targets.active, 0.0);
                if let Some(d) = targets.departing {
                    slot.snap_page(d, 0.0);
                }
                slot.scrim_opacity.snap(0.0);
            } else {
                if let Some(d) = targets.departing {
                    slot.set_page_with_velocity(d, dir_sign * measured_w, dir_sign * velocity);
                }
                slot.set_page(targets.active, 0.0);
                slot.scrim_opacity.set(0.0);
            }
        }
        NavPhaseInfo::Swiping { progress, width } => {
            slot.last_attempt.set(None);
            slot.clear_pending_push();
            for key in targets.covered {
                slot.snap_page(key, park_x);
            }
            if !slot.drag_active.get() {
                let w = if measured_w > 0.0 { measured_w } else { width };
                let o = page_offsets(progress, w, cfg, rtl);
                slot.snap_page(targets.active, o.top_x);
                if let Some(u) = targets.underlay {
                    slot.snap_page(u, o.underlay_x);
                }
                slot.scrim_opacity.snap(o.scrim_opacity);
            }
        }
        NavPhaseInfo::CancellingSwipe { velocity, attempt } if slot.last_attempt.get() != Some(attempt) => {
            slot.last_attempt.set(Some(attempt));
            slot.clear_pending_push();
            for key in targets.covered {
                slot.snap_page(key, park_x);
            }
            if measured_w <= 0.0 {
                slot.snap_page(targets.active, 0.0);
                if let Some(u) = targets.underlay {
                    slot.snap_page(u, 0.0);
                }
                slot.scrim_opacity.snap(0.0);
            } else {
                slot.set_page_with_velocity(targets.active, 0.0, dir_sign * velocity);
                if let Some(u) = targets.underlay {
                    slot.set_page(u, rest.underlay_x);
                }
                slot.scrim_opacity.set(rest.scrim_opacity);
            }
        }
        _ => {}
    }
}

fn build_page_layer(spec: &NavSpec, k: &Kit, page: NavigationPage, opts: PageLayerOpts<'_>) -> El {
    let slot_key = opts.slot_key;
    let is_active = opts.kind == LayerKind::Active;
    let chrome_prefix = if is_active { spec.key.clone() } else { format!("{slot_key}-inactive") };
    let [safe_top, safe_right, safe_bottom, safe_left] = spec.safe_area;
    let has_title = !page.title.trim().is_empty();
    let in_flow = spec.sizing == NavigationSizing::FitContent && is_active;
    let mut layer = col().key(slot_key);
    layer = if in_flow {
        layer.w_full().shrink().min_w(0.0).min_h(0.0)
    } else {
        layer.pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
    }
    .fill(page.background.unwrap_or(k.c.page));
    if is_active {
        layer = layer.focusable(true).tab_index(-1).keyboard_focus_only();
    }

    if !page.hide_bar {
        let mut leading = Vec::with_capacity(page.leading.len() + 1);
        if opts.show_back && !page.hide_back_button {
            let back_text = page.back_label.unwrap_or_else(|| spec.default_back_label.clone());
            let chevron = if opts.rtl { &glyphs::CHEVRON_RIGHT } else { &glyphs::CHEVRON_LEFT };
            let mut btn =
                Button::new(back_text).variant(ButtonVariant::Ghost).control_size(ControlSize::Large).icon(chevron);
            if let Some(h) = opts.back_handler {
                btn = btn.on_press(h);
            }
            leading.push(btn.build(k).key([chrome_prefix.as_str(), "-back"].concat()));
        }
        leading.extend(page.leading);

        let mut title_el = text(page.title.clone())
            .key([chrome_prefix.as_str(), "-title"].concat())
            .font(k.ty.ui_medium)
            .color(k.c.text_base)
            .truncate();
        if is_active {
            title_el = title_el.role("heading");
            if has_title {
                title_el = title_el.focusable(true).tab_index(-1).keyboard_focus_only();
            }
        }

        let center = row()
            .key([chrome_prefix.as_str(), "-bar-center"].concat())
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .center()
            .px(TITLE_CLEARANCE_X)
            .child(title_el);
        let bar_h = spec.bar_height.unwrap_or_else(|| k.touch_floor(NAV_BAR_HEIGHT + k.text_size(28.0) - 28.0));
        let mut band = row()
            .key([chrome_prefix.as_str(), "-bar-row"].concat())
            .w_full()
            .h(bar_h)
            .pl(BAR_PAD_X + safe_left)
            .pr(BAR_PAD_X + safe_right)
            .gap(8.0)
            .center_y()
            .child(center)
            .child(
                row()
                    .key([chrome_prefix.as_str(), "-bar-leading"].concat())
                    .gap(4.0)
                    .center_y()
                    .shrink()
                    .min_w(0.0)
                    .children(leading),
            )
            .child(row().key([chrome_prefix.as_str(), "-bar-spacer"].concat()).grow(1.0).a11y_hidden())
            .child(row().key([chrome_prefix.as_str(), "-bar-trailing"].concat()).gap(4.0).center_y().children(page.trailing));
        if is_active {
            band = band.role("toolbar");
            if let Some(lbl) = nonblank(page.title) {
                band = band.label(lbl);
            }
        }
        let hairline = el()
            .key([chrome_prefix.as_str(), "-bar-divider"].concat())
            .w_full()
            .h(k.divider_thickness())
            .fill(k.c.border_muted)
            .a11y_hidden();
        layer = layer.child(
            col()
                .key([chrome_prefix.as_str(), "-bar"].concat())
                .w_full()
                .pt(safe_top)
                .fill(page.bar_fill.unwrap_or(k.c.bg_base))
                .child(band)
                .child(hairline),
        );
    }

    let mut body = col().key([slot_key, "-body"].concat()).w_full().min_h(0.0).pl(safe_left).pr(safe_right);
    body = if in_flow { body.shrink() } else { body.grow(1.0) };
    if spec.pad_bottom_safe_area && safe_bottom > 0.0 {
        body = body.pb(safe_bottom);
    }
    layer.child(body.child(page.content))
}
