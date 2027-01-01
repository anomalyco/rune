//! Unit tests for the bounded thread-local ZST handler cache (`zst_cache`).

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

use rune_core::rest_hooks::run_thread_rest_hooks;

use super::zst_cache::{
    MAX_CACHE_LEN, MRU_LEN, PressStateOnly, PressTryTx, PressTx, all_slot_stats, cached_layout_tx,
    cached_press, clear_caches, layout_tx_cache_stats, press_cache_stats,
    with_press_cache_borrowed,
};
use crate::el::{LayoutTxFn, PressFn};
use crate::states::{States, downcast};
use crate::{El, Tx, TxHandler, el};

#[derive(Default)]
struct App {
    hits: usize,
}

struct Other;

thread_local! {
    static ZST_DROPS: Cell<usize> = const { Cell::new(0) };
}

struct DropZst;

impl Drop for DropZst {
    fn drop(&mut self) {
        ZST_DROPS.with(|c| c.set(c.get() + 1));
    }
}

fn press_of(node: &El) -> &PressFn {
    node.handlers
        .get()
        .expect("handlers allocated")
        .on_press
        .as_ref()
        .expect("on_press set")
}

fn drawn_of(node: &El) -> &LayoutTxFn {
    node.handlers
        .get()
        .expect("handlers allocated")
        .on_drawn_layout
        .as_ref()
        .expect("on_drawn_layout set")
}

fn make_press_state_only() -> El {
    el().on_press(|s: &mut App| s.hits += 1)
}

fn make_press_state_tx() -> El {
    el().on_press(|s: &mut App, _tx: &mut Tx| s.hits += 2)
}

fn make_tx_new() -> TxHandler {
    TxHandler::new(|s: &mut App, _| s.hits += 3)
}

fn make_tx_try_new() -> TxHandler {
    TxHandler::try_new(|s: &mut App, _| s.hits += 5)
}

fn make_drawn_layout_tx() -> El {
    el().on_drawn_layout_tx(|s: &mut App, _, _| s.hits += 7)
}

fn make_capturing_press(delta: usize) -> El {
    el().on_press(move |s: &mut App| s.hits += delta)
}

fn make_capturing_tx(delta: usize) -> TxHandler {
    TxHandler::new(move |s: &mut App, _| s.hits += delta)
}

fn make_capturing_drawn(delta: usize) -> El {
    el().on_drawn_layout_tx(move |s: &mut App, _, _| s.hits += delta)
}

fn make_drop_zst_press() -> El {
    let guard = DropZst;
    el().on_press(move |s: &mut App| {
        let _ = &guard;
        s.hits += 11;
    })
}

fn fn_ptr_a(s: &mut App) {
    s.hits += 13;
}

fn fn_ptr_b(s: &mut App) {
    s.hits += 17;
}

fn shared_tx_item(s: &mut App, _tx: &mut Tx) {
    s.hits += 19;
}

fn shared_state_only_item(s: &mut App) {
    s.hits += 23;
}

#[test]
fn non_capturing_handlers_share_rc_identity_and_capturing_do_not() {
    clear_caches();

    let p1 = make_press_state_only();
    let p2 = make_press_state_only();
    assert!(Rc::ptr_eq(press_of(&p1), press_of(&p2)));

    let pt1 = make_press_state_tx();
    let pt2 = make_press_state_tx();
    assert!(Rc::ptr_eq(press_of(&pt1), press_of(&pt2)));
    assert!(!Rc::ptr_eq(press_of(&p1), press_of(&pt1)));

    let t1 = make_tx_new();
    let t2 = make_tx_new();
    assert!(t1.ptr_eq(&t2));

    let tt1 = make_tx_try_new();
    let tt2 = make_tx_try_new();
    assert!(tt1.ptr_eq(&tt2));

    // Within MRU_LEN total entries the shared overflow map remains completely unallocated.
    assert_eq!(press_cache_stats(), (MRU_LEN, 0));

    let d1 = make_drawn_layout_tx();
    let d2 = make_drawn_layout_tx();
    assert!(Rc::ptr_eq(drawn_of(&d1), drawn_of(&d2)));
    // The 5th distinct entry spills one MRU item into the single shared overflow map.
    assert_eq!(layout_tx_cache_stats().0, 1);
    assert!(layout_tx_cache_stats().1 > 0);
    assert_eq!(layout_tx_cache_stats().1, press_cache_stats().1);

    // Function items are zero-sized with distinct types and cache cleanly.
    let fi1 = el().on_press(shared_state_only_item);
    let fi2 = el().on_press(shared_state_only_item);
    assert!(Rc::ptr_eq(press_of(&fi1), press_of(&fi2)));

    // Capturing closures bypass the cache and receive distinct `Rc`s.
    let cp1 = make_capturing_press(1);
    let cp2 = make_capturing_press(1);
    assert!(!Rc::ptr_eq(press_of(&cp1), press_of(&cp2)));

    let ct1 = make_capturing_tx(1);
    let ct2 = make_capturing_tx(1);
    assert!(!ct1.ptr_eq(&ct2));

    let cd1 = make_capturing_drawn(1);
    let cd2 = make_capturing_drawn(1);
    assert!(!Rc::ptr_eq(drawn_of(&cd1), drawn_of(&cd2)));

    // Function pointers are pointer-sized and must never alias each other.
    let fpa: fn(&mut App) = fn_ptr_a;
    let fpb: fn(&mut App) = fn_ptr_b;
    let fp_el_a = el().on_press(fpa);
    let fp_el_b = el().on_press(fpb);
    assert!(!Rc::ptr_eq(press_of(&fp_el_a), press_of(&fp_el_b)));

    // Zero-sized closures with `Drop` bypass the cache so their drop runs promptly.
    assert_eq!(std::mem::size_of::<DropZst>(), 0);
    assert!(std::mem::needs_drop::<DropZst>());
    ZST_DROPS.with(|c| c.set(0));
    {
        let dz1 = make_drop_zst_press();
        let dz2 = make_drop_zst_press();
        assert!(!Rc::ptr_eq(press_of(&dz1), press_of(&dz2)));
    }
    assert_eq!(ZST_DROPS.with(Cell::get), 2);

    // Invoking every cached and uncached handler runs the expected logic.
    let mut app = App::default();
    let mut tx = Tx::default();
    (press_of(&p1))(States::one(&mut app), &mut tx);
    (press_of(&pt1))(States::one(&mut app), &mut tx);
    (t1.0)(States::one(&mut app), &mut tx);
    (tt1.0)(States::one(&mut app), &mut tx);
    (drawn_of(&d1))(States::one(&mut app), [0.0; 4], &mut tx);
    (press_of(&fp_el_a))(States::one(&mut app), &mut tx);
    (press_of(&fp_el_b))(States::one(&mut app), &mut tx);
    assert_eq!(app.hits, 1 + 2 + 3 + 5 + 7 + 13 + 17);

    // `rest()` hook drains both caches and drops overflow map capacity to 0.
    drop((p2, pt1, pt2, t1, t2, tt1, tt2, d2, fi1, fi2));
    run_thread_rest_hooks();
    assert_eq!(press_cache_stats(), (0, 0));
    assert_eq!(layout_tx_cache_stats(), (0, 0));

    let p3 = make_press_state_only();
    let p4 = make_press_state_only();
    assert!(!Rc::ptr_eq(press_of(&p1), press_of(&p3)));
    assert!(Rc::ptr_eq(press_of(&p3), press_of(&p4)));

    let d3 = make_drawn_layout_tx();
    assert!(!Rc::ptr_eq(drawn_of(&d1), drawn_of(&d3)));

    clear_caches();
}

#[test]
fn wrapper_markers_prevent_collisions_for_same_state_and_fn() {
    clear_caches();

    let strict = TxHandler::new(shared_tx_item);
    let checked = TxHandler::try_new(shared_tx_item);
    assert!(!strict.ptr_eq(&checked));

    // `on_press` for `Fn(&mut S, &mut Tx)` delegates to `TxHandler::new` and shares its entry.
    let via_el = el().on_press(shared_tx_item);
    assert!(Rc::ptr_eq(press_of(&via_el), &strict.0));

    // Distinct marker tags passed directly to `cached_press` stay disjoint for the same `(S, F)`.
    fn wrap<F: Fn(&mut App, &mut Tx) + 'static>(f: F) -> PressFn {
        Rc::new(move |s, tx| f(downcast::<App>(s), tx))
    }
    let m_state = cached_press::<PressStateOnly, App, _>(shared_tx_item, wrap);
    let m_tx = cached_press::<PressTx, App, _>(shared_tx_item, wrap);
    let m_try = cached_press::<PressTryTx, App, _>(shared_tx_item, wrap);
    assert!(Rc::ptr_eq(&m_tx, &strict.0));
    assert!(Rc::ptr_eq(&m_try, &checked.0));
    assert!(!Rc::ptr_eq(&m_state, &m_tx));
    assert!(!Rc::ptr_eq(&m_state, &m_try));

    // Calling `checked` on an unrelated state skips silently (not `strict`'s panicking downcast).
    let mut other = Other;
    let mut tx = Tx::default();
    (checked.0)(States::one(&mut other), &mut tx);

    let mut app = App::default();
    (strict.0)(States::one(&mut app), &mut tx);
    (checked.0)(States::one(&mut app), &mut tx);
    assert_eq!(app.hits, 38);

    clear_caches();
}

#[test]
fn cache_enforces_cap_and_promotes_overflow_entries() {
    struct A;
    struct B;
    struct C;
    struct D;
    struct Extra;

    fn probe<Tag: 'static>() -> PressFn {
        cached_press::<Tag, App, _>(shared_tx_item, |f| -> PressFn {
            Rc::new(move |s, tx| f(downcast::<App>(s), tx))
        })
    }

    fn visit_4<P: 'static>(out: &mut Vec<PressFn>) {
        out.push(probe::<(P, A)>());
        out.push(probe::<(P, B)>());
        out.push(probe::<(P, C)>());
        out.push(probe::<(P, D)>());
    }

    fn visit_16<P: 'static>(out: &mut Vec<PressFn>) {
        visit_4::<(P, A)>(out);
        visit_4::<(P, B)>(out);
        visit_4::<(P, C)>(out);
        visit_4::<(P, D)>(out);
    }

    fn visit_64<P: 'static>(out: &mut Vec<PressFn>) {
        visit_16::<(P, A)>(out);
        visit_16::<(P, B)>(out);
        visit_16::<(P, C)>(out);
        visit_16::<(P, D)>(out);
    }

    fn visit_256(out: &mut Vec<PressFn>) {
        visit_64::<A>(out);
        visit_64::<B>(out);
        visit_64::<C>(out);
        visit_64::<D>(out);
    }

    clear_caches();
    let mut first = Vec::with_capacity(MAX_CACHE_LEN);
    visit_256(&mut first);
    assert_eq!(first.len(), MAX_CACHE_LEN);
    assert_eq!(press_cache_stats().0, MAX_CACHE_LEN);

    let addrs: HashSet<usize> = first
        .iter()
        .map(|rc| Rc::as_ptr(rc).cast::<()>().addr())
        .collect();
    assert_eq!(addrs.len(), MAX_CACHE_LEN);

    // Once full, additional distinct keys of the same handler type fall back without evicting.
    let e1 = probe::<Extra>();
    let e2 = probe::<Extra>();
    assert!(!Rc::ptr_eq(&e1, &e2));
    assert_eq!(press_cache_stats().0, MAX_CACHE_LEN);

    // Filling `PressFn` to `MAX_CACHE_LEN` must not starve other handler types in the shared cache.
    let d1 = make_drawn_layout_tx();
    let d2 = make_drawn_layout_tx();
    assert!(Rc::ptr_eq(drawn_of(&d1), drawn_of(&d2)));
    assert_eq!(layout_tx_cache_stats().0, 1);
    assert_eq!(press_cache_stats().0, MAX_CACHE_LEN);

    // Re-probing all 256 keys (including overflow-to-MRU promotions) still hits every entry.
    let mut second = Vec::with_capacity(MAX_CACHE_LEN);
    visit_256(&mut second);
    for (a, b) in first.iter().zip(&second) {
        assert!(Rc::ptr_eq(a, b));
    }
    assert_eq!(press_cache_stats().0, MAX_CACHE_LEN);

    run_thread_rest_hooks();
    assert_eq!(press_cache_stats(), (0, 0));
    assert_eq!(layout_tx_cache_stats(), (0, 0));
}

#[test]
fn reentrant_borrow_falls_back_without_panicking() {
    clear_caches();
    let (a, b) = with_press_cache_borrowed(|| (make_press_state_only(), make_press_state_only()));
    assert!(!Rc::ptr_eq(press_of(&a), press_of(&b)));
    assert_eq!(press_cache_stats(), (0, 0));
    clear_caches();
}

#[test]
fn extended_handlers_and_setters_share_rc_bypass_capturing_and_drain_on_rest() {
    use std::ops::Range;

    use super::{
        A11yActionHandler, ActionHandler, AnyPressHandler, BackGestureHandler, BoolHandler,
        ButtonHandler, DragActionHandler, DragEndHandler, DragHandler, EditLens,
        FieldMenuBuildHandler,
        FieldMenuPickHandler,
        GestureArenaHandler, HoverOffsetHandler, InputCopyHandler, InputPasteHandler,
        InputPressHandler, KeyHandler, LinkFocusHandler, LinkHandler, LinkHoverHandler,
        LinkSecondaryHandler, MagicTapHandler, MagnifyHandler, PasteContentHandler, PasteHandler,
        PhysicalInputHandler, PillPressHandler, PointerEvent, PointerHandler, PointerLockHandler,
        PointerPress, RotateHandler, ScrollBoolHandler, ScrollSnapHandler, SelectionChangeHandler,
        SelectionMenuBuildHandler, SelectionMenuPickHandler, SmartMagnifyHandler,
        SpellcheckLanguagesHandler, StepHandler, SystemContextMenuActionHandler,
        SystemContextMenuBuildHandler, TouchHandler, ValueHandler,
        VisibleRowsDetailHandler, VisibleRowsHandler, WheelHandler,
    };
    use crate::edit::TextEdit;
    use crate::el::{Drag, InputPress, VisibleRows, text_input};
    use crate::states::{StateAccess, StateRef, StatesRef};
    use crate::tok::TextStyle;
    use crate::{
        ArenaOutput, BackGestureEvent, ClipboardContent, DragItem, DragOperation, DragOutcome,
        FieldMenuContext,
        GestureArena, Key, KeyEvent, MagnifyEvent, PhysicalInput, PointerButton, PopupMenu,
        RotateEvent, SelectionChange, SelectionMenuContext, TouchEvent, WheelEvent, a11y,
    };

    fn assert_distinct<T: ?Sized>(items: &[&Rc<T>]) {
        for i in 0..items.len() {
            for j in (i + 1)..items.len() {
                assert!(!Rc::ptr_eq(items[i], items[j]), "entries {i} and {j} aliased");
            }
        }
    }

    fn s_step(s: &mut App, d: i32, _: &mut Tx) { s.hits = s.hits.wrapping_add(d as usize); }
    fn s_val(s: &mut App, _: f64, _: &mut Tx) { s.hits += 1; }
    fn s_mag(_: &mut App, _: MagnifyEvent, _: &mut Tx) -> bool { false }
    fn s_a11y(_: &mut App, _: &str, _: a11y::Action, _: &mut Tx) -> bool { false }
    fn s_magic(s: &mut App, _: &mut Tx) -> bool { s.hits += 1; true }
    fn s_back(_: &mut App, _: BackGestureEvent, _: &mut Tx) -> bool { false }
    fn s_lock(s: &mut App, _: [f32; 2], _: &mut Tx) { s.hits += 1; }
    fn s_phys(_: &mut App, _: &PhysicalInput, _: &mut Tx) -> bool { false }
    fn a_phys(_: &PhysicalInput, _: &mut Tx) -> bool { false }
    fn e_phys(_: StateAccess<'_>, _: &PhysicalInput, _: &mut Tx) -> bool { false }
    fn s_vis_rows(_: &mut App, _: Range<usize>) -> bool { true }
    fn s_vis_detail(_: &mut App, _: VisibleRows) -> bool { true }
    fn s_scroll_bool(_: &mut App, _: bool) -> bool { true }
    fn s_snap(_: &mut App, _: Option<&str>) -> bool { true }
    fn s_sel(_: &mut App, _: &SelectionChange, _: &mut Tx) {}
    fn s_rot(_: &mut App, _: RotateEvent, _: &mut Tx) -> bool { false }
    fn s_smart(_: &mut App, _: f32, _: f32, _: &mut Tx) -> bool { false }
    fn s_btn(_: &mut App, _: PointerButton, _: &mut Tx) -> bool { false }
    fn s_drag_action(_: &mut App, _: Option<DragOperation>, _: &mut Tx) {}
    fn s_drag_end(_: &mut App, _: DragOutcome, _: &mut Tx) {}
    fn s_any_press(_: &mut App, _: PointerButton, _: PointerEvent, _: &mut Tx) {}
    fn s_langs(_: &mut App, _: Vec<String>, _: &mut Tx) {}
    fn s_touch(_: &mut App, _: TouchEvent, _: &mut Tx) -> bool { false }
    fn s_arena(_: &mut App, _: ArenaOutput, _: &mut Tx) {}
    fn a_arena(_: ArenaOutput, _: &mut Tx) {}
    fn g_setup(_: &mut GestureArena) {}
    fn s_paste(_: &mut App, _: &ClipboardContent, _: &mut Tx) -> bool { false }
    fn s_copy(_: &mut App, _: bool, _: &mut Tx) -> Option<ClipboardContent> { None }
    fn s_ipress(_: &mut App, _: &InputPress, _: &mut Tx) -> bool { false }
    fn s_link(_: &mut App, _: &str, _: &mut Tx) {}
    fn s_link_sec(_: &mut App, _: &str, _: PointerPress, _: &mut Tx) {}
    fn s_link_hf(_: &mut App, _: Option<&str>, _: Option<[f32; 4]>, _: &mut Tx) {}
    fn s_hover_off(_: &mut App, _: Option<usize>, _: &mut Tx) {}
    fn s_pill(_: &mut App, _: &str, _: PointerPress, _: &mut Tx) -> bool { false }
    fn s_fm_build(_: &mut App, _: &FieldMenuContext, m: PopupMenu) -> PopupMenu { m }
    fn s_fm_pick(_: &mut App, _: &str, _: &FieldMenuContext, _: &mut Tx) {}
    fn s_paste_txt(s: &mut App, txt: &str, _: &mut Tx) { s.hits += txt.len(); }
    fn s_paste_raw(s: &mut App, c: &ClipboardContent, _: &mut Tx) { s.hits += c.text().len(); }
    fn s_ptr_win(_: &mut App, _: PointerPress) {}
    fn s_ptr(_: &mut App, _: PointerEvent, _: &mut Tx) {}
    fn a_ptr(_: PointerEvent, _: &mut Tx) {}
    fn s_hover(s: &mut App) { s.hits += 1; }
    fn s_bool(_: &mut App, _: bool, _: &mut Tx) {}
    fn a_bool(_: bool, _: &mut Tx) {}
    fn s_key(s: &mut App, _: &KeyEvent, _: &mut Tx) -> bool { s.hits += 1; true }
    fn s_wheel(_: &mut App, _: WheelEvent, _: &mut Tx) -> bool { false }
    fn a_wheel(_: WheelEvent, _: &mut Tx) -> bool { false }
    fn a_mag(_: MagnifyEvent, _: &mut Tx) -> bool { false }
    fn a_touch(_: TouchEvent, _: &mut Tx) -> bool { false }
    fn a_action(_: &mut Tx) -> bool { true }
    fn e_action(_: StateAccess<'_>, _: &mut Tx) -> bool { true }
    fn s_drag(_: &mut App, _: &mut Drag, _: &mut Tx) {}
    fn s_sec_press(_: &mut App, _: PointerPress, _: &mut Tx) {}
    fn s_drag_out(_: &App) -> Option<DragItem> { None }
    fn e_drag_out(_: StateRef<'_>) -> Option<DragItem> { None }
    fn a_drag_out() -> Option<DragItem> { None }
    fn s_anim(s: &mut App, token: u64, finished: bool, _: &mut Tx) {
        if finished { s.hits += token as usize; }
    }
    fn e_anim(_: StateAccess<'_>, _: u64, _: bool, _: &mut Tx) {}
    fn a_anim(_: u64, _: bool, _: &mut Tx) {}
    fn s_sm_build(_: &App, _: &SelectionMenuContext, m: PopupMenu) -> PopupMenu { m }
    fn a_sm_build(_: &SelectionMenuContext, m: PopupMenu) -> PopupMenu { m }
    fn e_sm_build(_: StateRef<'_>, _: &SelectionMenuContext, m: PopupMenu) -> PopupMenu { m }
    fn s_sm_pick(_: &mut App, _: &str, _: &SelectionMenuContext, _: &mut Tx) {}
    fn s_scm_build(_: &App) -> PopupMenu { PopupMenu::new() }
    fn s_sdi(_: &App, _: &crate::TextSelection) -> Option<crate::DragImage> { None }
    fn e_sdi(_: StateRef<'_>, _: &crate::TextSelection) -> Option<crate::DragImage> { None }
    fn a_sdi(_: &crate::TextSelection) -> Option<crate::DragImage> { None }
    fn g_allow(_: (f32, f32), _: bool) -> bool { true }

    clear_caches();
    assert_eq!(all_slot_stats().len(), 47);
    assert!(all_slot_stats().iter().all(|&s| s == (0, 0)));

    // Populate the remaining 8 handles from handles.rs
    let st = StepHandler::new(s_step);
    assert!(st.ptr_eq(&StepHandler::new(s_step)));
    assert!(ValueHandler::new(s_val).ptr_eq(&ValueHandler::new(s_val)));
    assert!(MagnifyHandler::new(s_mag).ptr_eq(&MagnifyHandler::new(s_mag)));
    assert!(A11yActionHandler::new(s_a11y).ptr_eq(&A11yActionHandler::new(s_a11y)));
    let mt = MagicTapHandler::new(s_magic);
    assert!(mt.ptr_eq(&MagicTapHandler::new(s_magic)));
    assert!(BackGestureHandler::new(s_back).ptr_eq(&BackGestureHandler::new(s_back)));
    assert!(PointerLockHandler::new(s_lock).ptr_eq(&PointerLockHandler::new(s_lock)));
    let ph_n = PhysicalInputHandler::new(s_phys);
    let ph_a = PhysicalInputHandler::any(a_phys);
    let ph_e = PhysicalInputHandler::from_erased(e_phys);
    assert!(ph_n.ptr_eq(&PhysicalInputHandler::new(s_phys)));
    assert!(ph_a.ptr_eq(&PhysicalInputHandler::any(a_phys)));
    assert!(ph_e.ptr_eq(&PhysicalInputHandler::from_erased(e_phys)));
    assert_distinct(&[&ph_n.0, &ph_a.0, &ph_e.0]);

    // ActionHandler / El::on_action_* share MagicTapFn's slot with disjoint tags
    let ac_n = ActionHandler::new(s_magic);
    let ac_t = ActionHandler::try_new(s_magic);
    let ac_a = ActionHandler::any(a_action);
    let ac_e = ActionHandler::from_erased(e_action);
    assert!(ac_n.ptr_eq(&ActionHandler::new(s_magic)));
    assert!(ac_t.ptr_eq(&ActionHandler::try_new(s_magic)));
    assert!(ac_a.ptr_eq(&ActionHandler::any(a_action)));
    assert!(ac_e.ptr_eq(&ActionHandler::from_erased(e_action)));
    let ae1 = el().on_action_id("save", s_magic);
    let ae2 = el().on_action_id("save", s_magic);
    let aa1 = el().on_action_any("quit", a_action);
    let aa2 = el().on_action_any("quit", a_action);
    let r_ae = &ae1.handlers.keymap.as_ref().unwrap().actions[0].handler;
    let r_aa = &aa1.handlers.keymap.as_ref().unwrap().actions[0].handler;
    assert!(Rc::ptr_eq(r_ae, &ae2.handlers.keymap.as_ref().unwrap().actions[0].handler));
    assert!(Rc::ptr_eq(r_aa, &aa2.handlers.keymap.as_ref().unwrap().actions[0].handler));
    assert_distinct(&[&mt.0, &ac_n.0, &ac_t.0, &ac_a.0, &ac_e.0, r_ae, r_aa]);
    let dual = el().on_action_id("save", s_magic).on_action_id("save_as", s_magic);
    let dual_actions = &dual.handlers.keymap.as_ref().unwrap().actions;
    assert_eq!(dual_actions.len(), 2);
    assert_eq!(dual_actions[0].id, "save");
    assert_eq!(dual_actions[1].id, "save_as");
    assert!(Rc::ptr_eq(&dual_actions[0].handler, r_ae));
    assert!(Rc::ptr_eq(&dual_actions[1].handler, r_ae));

    // observers.rs handles + on_gesture_arena_handler setup
    assert!(VisibleRowsHandler::new(s_vis_rows).ptr_eq(&VisibleRowsHandler::new(s_vis_rows)));
    assert!(VisibleRowsDetailHandler::new(s_vis_detail).ptr_eq(&VisibleRowsDetailHandler::new(s_vis_detail)));
    assert!(ScrollBoolHandler::new(s_scroll_bool).ptr_eq(&ScrollBoolHandler::new(s_scroll_bool)));
    assert!(ScrollSnapHandler::new(s_snap).ptr_eq(&ScrollSnapHandler::new(s_snap)));
    assert!(SelectionChangeHandler::new(s_sel).ptr_eq(&SelectionChangeHandler::new(s_sel)));
    assert!(RotateHandler::new(s_rot).ptr_eq(&RotateHandler::new(s_rot)));
    assert!(SmartMagnifyHandler::new(s_smart).ptr_eq(&SmartMagnifyHandler::new(s_smart)));
    assert!(ButtonHandler::new(s_btn).ptr_eq(&ButtonHandler::new(s_btn)));
    let da_h = DragActionHandler::new(s_drag_action);
    assert!(da_h.ptr_eq(&DragActionHandler::new(s_drag_action)));
    let (da1, da2) = (el().on_drag_action(s_drag_action), el().on_drag_action(s_drag_action));
    assert!(Rc::ptr_eq(da1.handlers.on_drag_action.as_ref().unwrap(), da2.handlers.on_drag_action.as_ref().unwrap()));
    assert!(Rc::ptr_eq(da1.handlers.on_drag_action.as_ref().unwrap(), &da_h.0));
    assert!(DragEndHandler::new(s_drag_end).ptr_eq(&DragEndHandler::new(s_drag_end)));
    assert!(AnyPressHandler::new(s_any_press).ptr_eq(&AnyPressHandler::new(s_any_press)));
    assert!(SpellcheckLanguagesHandler::new(s_langs).ptr_eq(&SpellcheckLanguagesHandler::new(s_langs)));
    assert!(TouchHandler::new(s_touch).ptr_eq(&TouchHandler::new(s_touch)));
    let ga_h = GestureArenaHandler::new(s_arena);
    assert!(ga_h.ptr_eq(&GestureArenaHandler::new(s_arena)));
    let gah1 = el().on_gesture_arena_handler(g_setup, ga_h.clone());
    let gah2 = el().on_gesture_arena_handler(g_setup, ga_h);
    let r_gah_s = &gah1.handlers.gestures.as_ref().unwrap().gesture_arena.as_ref().unwrap().setup;
    assert!(Rc::ptr_eq(r_gah_s, &gah2.handlers.gestures.as_ref().unwrap().gesture_arena.as_ref().unwrap().setup));

    // text.rs handles (including LinkHover/LinkFocus alias split and PasteHandler/PasteContentHandler)
    assert!(InputPressHandler::new(s_ipress).ptr_eq(&InputPressHandler::new(s_ipress)));
    let lk_h = LinkHandler::new(s_link);
    assert!(lk_h.ptr_eq(&LinkHandler::new(s_link)));
    assert!(LinkSecondaryHandler::new(s_link_sec).ptr_eq(&LinkSecondaryHandler::new(s_link_sec)));
    let lh = LinkHoverHandler::new(s_link_hf);
    let lf = LinkFocusHandler::new(s_link_hf);
    assert!(lh.ptr_eq(&LinkHoverHandler::new(s_link_hf)));
    assert!(lf.ptr_eq(&LinkFocusHandler::new(s_link_hf)));
    assert!(!Rc::ptr_eq(&lh.0, &lf.0));
    assert!(HoverOffsetHandler::new(s_hover_off).ptr_eq(&HoverOffsetHandler::new(s_hover_off)));
    let ip_h = InputPasteHandler::new(s_paste);
    assert!(ip_h.ptr_eq(&InputPasteHandler::new(s_paste)));
    assert!(InputCopyHandler::new(s_copy).ptr_eq(&InputCopyHandler::new(s_copy)));
    assert!(PillPressHandler::new(s_pill).ptr_eq(&PillPressHandler::new(s_pill)));
    assert!(FieldMenuBuildHandler::new(s_fm_build).ptr_eq(&FieldMenuBuildHandler::new(s_fm_build)));
    assert!(FieldMenuPickHandler::new(s_fm_pick).ptr_eq(&FieldMenuPickHandler::new(s_fm_pick)));
    let pt_h = PasteHandler::new(s_paste_txt);
    let pc_h = PasteContentHandler::new(s_paste_raw);
    assert!(pt_h.ptr_eq(&PasteHandler::new(s_paste_txt)));
    assert!(pc_h.ptr_eq(&PasteContentHandler::new(s_paste_raw)));
    assert_distinct(&[&ip_h.0, &pt_h.0, &pc_h.0]);

    // layout/pointer.rs setters stay cached and pairwise disjoint
    let pm1 = el().on_pointer_move(s_ptr_win);
    let pm2 = el().on_pointer_move(s_ptr_win);
    let pml1 = el().on_pointer_move_local(s_ptr);
    let pml2 = el().on_pointer_move_local(s_ptr);
    let pma1 = el().on_pointer_move_any(a_ptr);
    let pma2 = el().on_pointer_move_any(a_ptr);
    let hv1 = el().on_hover(s_hover).on_hover_change(s_bool).on_pressing_change(s_bool);
    let hv2 = el().on_hover(s_hover).on_hover_change(s_bool).on_pressing_change(s_bool);
    let hva1 = el().on_hover_change_any(a_bool).on_pressing_change_any(a_bool);
    let hva2 = el().on_hover_change_any(a_bool).on_pressing_change_any(a_bool);
    let r_pm = pm1.handlers.on_pointer_move.as_ref().unwrap();
    let r_pml = pml1.handlers.on_pointer_move.as_ref().unwrap();
    let r_pma = pma1.handlers.on_pointer_move.as_ref().unwrap();
    assert!(Rc::ptr_eq(r_pm, pm2.handlers.on_pointer_move.as_ref().unwrap()));
    assert!(Rc::ptr_eq(r_pml, pml2.handlers.on_pointer_move.as_ref().unwrap()));
    assert!(Rc::ptr_eq(r_pma, pma2.handlers.on_pointer_move.as_ref().unwrap()));
    assert_distinct(&[r_pm, r_pml, r_pma, &PointerHandler::new(s_ptr).0]);
    let r_hv = hv1.handlers.on_hover.as_ref().unwrap();
    let r_hc = hv1.handlers.on_hover_change.as_ref().unwrap();
    let r_pc = hv1.handlers.on_pressing_change.as_ref().unwrap();
    let r_hca = hva1.handlers.on_hover_change.as_ref().unwrap();
    let r_pca = hva1.handlers.on_pressing_change.as_ref().unwrap();
    assert!(Rc::ptr_eq(r_hv, hv2.handlers.on_hover.as_ref().unwrap()));
    assert!(Rc::ptr_eq(r_hc, hv2.handlers.on_hover_change.as_ref().unwrap()));
    assert!(Rc::ptr_eq(r_pc, hv2.handlers.on_pressing_change.as_ref().unwrap()));
    assert!(Rc::ptr_eq(r_hca, hva2.handlers.on_hover_change.as_ref().unwrap()));
    assert!(Rc::ptr_eq(r_pca, hva2.handlers.on_pressing_change.as_ref().unwrap()));

    // focus/modal.rs setters
    let md1 = el().modal(true, s_hover).on_escape(shared_tx_item).key_layer(s_key).key_layer_up(s_key);
    let md2 = el().modal(true, s_hover).on_escape(shared_tx_item).key_layer(s_key).key_layer_up(s_key);
    let mdt1 = el().modal_tx(false, shared_tx_item).chain_on_escape(shared_tx_item);
    let mdt2 = el().modal_tx(false, shared_tx_item).chain_on_escape(shared_tx_item);
    let r_md = md1.handlers.modal.as_ref().unwrap().dismiss.as_ref().unwrap();
    let r_mdt = mdt1.handlers.modal.as_ref().unwrap().dismiss.as_ref().unwrap();
    let r_esc = md1.handlers.on_escape.as_ref().unwrap();
    let r_cesc = mdt1.handlers.on_escape.as_ref().unwrap();
    let r_kl = md1.handlers.key_layer.as_ref().unwrap();
    let r_klu = md1.handlers.key_layer_up.as_ref().unwrap();
    assert!(Rc::ptr_eq(r_md, md2.handlers.modal.as_ref().unwrap().dismiss.as_ref().unwrap()));
    assert!(Rc::ptr_eq(r_mdt, mdt2.handlers.modal.as_ref().unwrap().dismiss.as_ref().unwrap()));
    assert!(Rc::ptr_eq(r_esc, md2.handlers.on_escape.as_ref().unwrap()));
    assert!(Rc::ptr_eq(r_cesc, mdt2.handlers.on_escape.as_ref().unwrap()));
    assert!(Rc::ptr_eq(r_kl, md2.handlers.key_layer.as_ref().unwrap()));
    assert!(Rc::ptr_eq(r_klu, md2.handlers.key_layer_up.as_ref().unwrap()));

    // layout.rs el_cold_setters! (focus_cb1, handlers_cb1, handlers_any1, input_cb0, input_cb1)
    let fc1 = el().on_key(s_key).on_key_preview(s_key).on_step_limit(s_bool).on_set_value(s_val)
        .on_focus_change(s_bool).on_focus_within_change(s_bool).on_spellcheck_languages(s_langs);
    let fc2 = el().on_key(s_key).on_key_preview(s_key).on_step_limit(s_bool).on_set_value(s_val)
        .on_focus_change(s_bool).on_focus_within_change(s_bool).on_spellcheck_languages(s_langs);
    let fca1 = el().on_focus_change_any(a_bool).on_focus_within_change_any(a_bool);
    let fca2 = el().on_focus_change_any(a_bool).on_focus_within_change_any(a_bool);
    let r_k = fc1.cold.focus.key.as_ref().unwrap();
    let r_kp = fc1.cold.focus.key_preview.as_ref().unwrap();
    assert!(Rc::ptr_eq(r_k, fc2.cold.focus.key.as_ref().unwrap()));
    assert!(Rc::ptr_eq(r_kp, fc2.cold.focus.key_preview.as_ref().unwrap()));
    assert!(Rc::ptr_eq(fc1.cold.focus.step_limit.as_ref().unwrap(), fc2.cold.focus.step_limit.as_ref().unwrap()));
    assert!(Rc::ptr_eq(fc1.cold.focus.set_value.as_ref().unwrap(), fc2.cold.focus.set_value.as_ref().unwrap()));
    assert!(Rc::ptr_eq(fc1.handlers.on_focus_change.as_ref().unwrap(), fc2.handlers.on_focus_change.as_ref().unwrap()));
    assert!(Rc::ptr_eq(fc1.handlers.on_focus_within_change.as_ref().unwrap(), fc2.handlers.on_focus_within_change.as_ref().unwrap()));
    assert!(Rc::ptr_eq(fc1.handlers.on_spellcheck_languages.as_ref().unwrap(), fc2.handlers.on_spellcheck_languages.as_ref().unwrap()));
    assert!(Rc::ptr_eq(fca1.handlers.on_focus_change.as_ref().unwrap(), fca2.handlers.on_focus_change.as_ref().unwrap()));
    assert!(Rc::ptr_eq(fca1.handlers.on_focus_within_change.as_ref().unwrap(), fca2.handlers.on_focus_within_change.as_ref().unwrap()));
    assert_distinct(&[
        r_hc, r_pc, r_hca, r_pca,
        fc1.cold.focus.step_limit.as_ref().unwrap(),
        fc1.handlers.on_focus_change.as_ref().unwrap(),
        fc1.handlers.on_focus_within_change.as_ref().unwrap(),
        fca1.handlers.on_focus_change.as_ref().unwrap(),
        fca1.handlers.on_focus_within_change.as_ref().unwrap(),
        &BoolHandler::new(s_bool).0,
    ]);

    let edit = TextEdit::new("");
    let style = TextStyle::new(14.0, 400.0);
    let in1 = text_input(&edit, style).on_input_change(shared_tx_item).on_input_selection(shared_tx_item)
        .on_input_paste(s_paste).on_input_copy(s_copy).on_input_key(s_key);
    let in2 = text_input(&edit, style).on_input_change(shared_tx_item).on_input_selection(shared_tx_item)
        .on_input_paste(s_paste).on_input_copy(s_copy).on_input_key(s_key);
    let is1 = in1.cold.input.as_deref().unwrap();
    let is2 = in2.cold.input.as_deref().unwrap();
    assert!(Rc::ptr_eq(is1.change.as_ref().unwrap(), is2.change.as_ref().unwrap()));
    assert!(Rc::ptr_eq(is1.selection_change.as_ref().unwrap(), is2.selection_change.as_ref().unwrap()));
    assert!(Rc::ptr_eq(is1.paste.as_ref().unwrap(), is2.paste.as_ref().unwrap()));
    assert!(Rc::ptr_eq(is1.copy.as_ref().unwrap(), is2.copy.as_ref().unwrap()));
    assert!(Rc::ptr_eq(is1.key.as_ref().unwrap(), is2.key.as_ref().unwrap()));
    assert!(!Rc::ptr_eq(is1.paste.as_ref().unwrap(), &ip_h.0));

    // input/canvas_input.rs setters
    let cv1 = el().on_wheel(s_wheel).on_magnify(s_mag).on_rotate(s_rot).on_smart_magnify(s_smart)
        .on_button(s_btn).on_touch(s_touch).on_gesture_arena(g_setup, s_arena).on_key_up(s_key);
    let cv2 = el().on_wheel(s_wheel).on_magnify(s_mag).on_rotate(s_rot).on_smart_magnify(s_smart)
        .on_button(s_btn).on_touch(s_touch).on_gesture_arena(g_setup, s_arena).on_key_up(s_key);
    let cva1 = el().on_wheel_any(a_wheel).on_magnify_any(a_mag).on_touch_any(a_touch).on_gesture_arena_any(g_setup, a_arena);
    let cva2 = el().on_wheel_any(a_wheel).on_magnify_any(a_mag).on_touch_any(a_touch).on_gesture_arena_any(g_setup, a_arena);
    let g1 = cv1.handlers.gestures.as_ref().unwrap();
    let g2 = cv2.handlers.gestures.as_ref().unwrap();
    let ga1 = cva1.handlers.gestures.as_ref().unwrap();
    let ga2 = cva2.handlers.gestures.as_ref().unwrap();
    assert!(Rc::ptr_eq(g1.wheel.as_ref().unwrap(), g2.wheel.as_ref().unwrap()));
    assert!(!Rc::ptr_eq(g1.wheel.as_ref().unwrap(), &WheelHandler::new(s_wheel).0));
    assert!(Rc::ptr_eq(g1.magnify.as_ref().unwrap(), g2.magnify.as_ref().unwrap()));
    assert!(Rc::ptr_eq(g1.rotate.as_ref().unwrap(), g2.rotate.as_ref().unwrap()));
    assert!(Rc::ptr_eq(g1.smart_magnify.as_ref().unwrap(), g2.smart_magnify.as_ref().unwrap()));
    assert!(Rc::ptr_eq(g1.button.as_ref().unwrap(), g2.button.as_ref().unwrap()));
    assert!(Rc::ptr_eq(g1.touch.as_ref().unwrap(), g2.touch.as_ref().unwrap()));
    assert!(Rc::ptr_eq(&g1.gesture_arena.as_ref().unwrap().setup, &g2.gesture_arena.as_ref().unwrap().setup));
    assert!(Rc::ptr_eq(&g1.gesture_arena.as_ref().unwrap().handler, &g2.gesture_arena.as_ref().unwrap().handler));
    assert!(!Rc::ptr_eq(&g1.gesture_arena.as_ref().unwrap().setup, r_gah_s));
    assert!(Rc::ptr_eq(ga1.wheel.as_ref().unwrap(), ga2.wheel.as_ref().unwrap()));
    assert!(Rc::ptr_eq(ga1.magnify.as_ref().unwrap(), ga2.magnify.as_ref().unwrap()));
    assert!(Rc::ptr_eq(ga1.touch.as_ref().unwrap(), ga2.touch.as_ref().unwrap()));
    assert!(Rc::ptr_eq(&ga1.gesture_arena.as_ref().unwrap().handler, &ga2.gesture_arena.as_ref().unwrap().handler));
    let r_ku = cv1.cold.focus.key_up.as_ref().unwrap();
    assert!(Rc::ptr_eq(r_ku, cv2.cold.focus.key_up.as_ref().unwrap()));
    assert_distinct(&[r_kl, r_klu, r_k, r_kp, is1.key.as_ref().unwrap(), r_ku, &KeyHandler::new(s_key).0]);

    // scroll.rs setters
    let sc1 = el().on_at_bottom_if(s_scroll_bool).on_growth_settled_tx(shared_tx_item)
        .on_far_from_bottom_if(10.0, None, s_scroll_bool).on_near_top_if(10.0, s_scroll_bool);
    let sc2 = el().on_at_bottom_if(s_scroll_bool).on_growth_settled_tx(shared_tx_item)
        .on_far_from_bottom_if(10.0, None, s_scroll_bool).on_near_top_if(10.0, s_scroll_bool);
    let tg1 = el().on_scroll_tail_gap_if(10.0, s_scroll_bool);
    let tg2 = el().on_scroll_tail_gap_if(10.0, s_scroll_bool);
    let r_ab = sc1.handlers.on_at_bottom.as_ref().unwrap();
    let r_gs = sc1.handlers.on_growth_settled.as_ref().unwrap();
    let r_fb = &sc1.handlers.on_far_from_bottom.as_ref().unwrap().2;
    let r_tg = &tg1.handlers.on_far_from_bottom.as_ref().unwrap().2;
    let r_nt = &sc1.handlers.on_near_top.as_ref().unwrap().1;
    assert!(Rc::ptr_eq(r_ab, sc2.handlers.on_at_bottom.as_ref().unwrap()));
    assert!(Rc::ptr_eq(r_gs, sc2.handlers.on_growth_settled.as_ref().unwrap()));
    assert!(Rc::ptr_eq(r_fb, &sc2.handlers.on_far_from_bottom.as_ref().unwrap().2));
    assert!(Rc::ptr_eq(r_tg, &tg2.handlers.on_far_from_bottom.as_ref().unwrap().2));
    assert!(Rc::ptr_eq(r_nt, &sc2.handlers.on_near_top.as_ref().unwrap().1));
    assert_distinct(&[r_ab, r_fb, r_tg, r_nt]);
    assert_distinct(&[
        r_hv, r_md, r_mdt, r_esc, r_cesc, r_gs,
        is1.change.as_ref().unwrap(), is1.selection_change.as_ref().unwrap(),
    ]);

    // selection_menu.rs & system_context_menu.rs handles + setters (action shares LINK_CACHE)
    let sm_b = SelectionMenuBuildHandler::new(s_sm_build);
    let sm_ba = SelectionMenuBuildHandler::any(a_sm_build);
    let sm_be = SelectionMenuBuildHandler::from_erased(e_sm_build);
    let sm_p = SelectionMenuPickHandler::new(s_sm_pick);
    assert!(sm_b.ptr_eq(&SelectionMenuBuildHandler::new(s_sm_build)));
    assert!(sm_ba.ptr_eq(&SelectionMenuBuildHandler::any(a_sm_build)));
    assert!(sm_be.ptr_eq(&SelectionMenuBuildHandler::from_erased(e_sm_build)));
    assert!(sm_p.ptr_eq(&SelectionMenuPickHandler::new(s_sm_pick)));
    let sm1 = el().selection_menu(s_sm_build, s_sm_pick);
    let sm2 = el().selection_menu(s_sm_build, s_sm_pick);
    let sms1 = sm1.handlers.selection_menu.as_deref().unwrap();
    let sms2 = sm2.handlers.selection_menu.as_deref().unwrap();
    assert!(Rc::ptr_eq(&sms1.build, &sms2.build) && Rc::ptr_eq(&sms1.on_pick, &sms2.on_pick));
    assert_distinct(&[&sms1.build, &sm_b.0, &sm_ba.0, &sm_be.0]);
    assert!(!Rc::ptr_eq(&sms1.on_pick, &sm_p.0));
    let scm_b = SystemContextMenuBuildHandler::new(s_scm_build);
    let scm_a = SystemContextMenuActionHandler::new(s_link);
    assert!(scm_b.ptr_eq(&SystemContextMenuBuildHandler::new(s_scm_build)));
    assert!(scm_a.ptr_eq(&SystemContextMenuActionHandler::new(s_link)));
    let scm1 = el().system_context_menu(s_scm_build, s_link);
    let scm2 = el().system_context_menu(s_scm_build, s_link);
    let scms1 = scm1.handlers.system_context_menu.as_deref().unwrap();
    let scms2 = scm2.handlers.system_context_menu.as_deref().unwrap();
    assert!(Rc::ptr_eq(&scms1.build, &scms2.build) && Rc::ptr_eq(&scms1.on_action, &scms2.on_action));
    assert!(!Rc::ptr_eq(&scms1.build, &scm_b.0));
    assert_distinct(&[&lk_h.0, &scm_a.0, &scms1.on_action]);
    let sdi1 = el().selection_drag_image(s_sdi);
    let sdi2 = el().selection_drag_image(s_sdi);
    let sdi_e1 = el().selection_drag_image_handler(e_sdi);
    let sdi_e2 = el().selection_drag_image_handler(e_sdi);
    let sdi_a1 = el().selection_drag_image_any(a_sdi);
    let sdi_a2 = el().selection_drag_image_any(a_sdi);
    assert!(Rc::ptr_eq(sdi1.handlers.selection_drag_image.as_ref().unwrap(), sdi2.handlers.selection_drag_image.as_ref().unwrap()));
    assert!(Rc::ptr_eq(sdi_e1.handlers.selection_drag_image.as_ref().unwrap(), sdi_e2.handlers.selection_drag_image.as_ref().unwrap()));
    assert!(Rc::ptr_eq(sdi_a1.handlers.selection_drag_image.as_ref().unwrap(), sdi_a2.handlers.selection_drag_image.as_ref().unwrap()));
    assert_distinct(&[
        sdi1.handlers.selection_drag_image.as_ref().unwrap(),
        sdi_e1.handlers.selection_drag_image.as_ref().unwrap(),
        sdi_a1.handlers.selection_drag_image.as_ref().unwrap(),
    ]);

    // long_press.rs, press_drag.rs, setters.rs, observers.rs, and empty-slot chain_on_* setters
    let lp1 = el().on_long_press(s_ptr).on_long_press_drag(s_drag);
    let lp2 = el().on_long_press(s_ptr).on_long_press_drag(s_drag);
    let lps1 = lp1.handlers.long_press.as_deref().unwrap();
    let lps2 = lp2.handlers.long_press.as_deref().unwrap();
    assert!(Rc::ptr_eq(lps1.on_press.as_ref().unwrap(), lps2.on_press.as_ref().unwrap()));
    assert!(!Rc::ptr_eq(lps1.on_press.as_ref().unwrap(), &PointerHandler::new(s_ptr).0));
    assert!(Rc::ptr_eq(lps1.on_drag.as_ref().unwrap(), lps2.on_drag.as_ref().unwrap()));
    assert!(!Rc::ptr_eq(lps1.on_drag.as_ref().unwrap(), &DragHandler::new(s_drag).0));
    let sp1 = el().on_secondary_press(s_sec_press);
    let sp2 = el().on_secondary_press(s_sec_press);
    let r_sp = sp1.handlers.on_secondary_press.as_ref().unwrap();
    assert!(Rc::ptr_eq(r_sp, sp2.handlers.on_secondary_press.as_ref().unwrap()));
    assert_distinct(&[r_sp, r_pm, &PointerHandler::new(s_ptr).0]);
    let (do_n1, do_n2) = (el().drag_out(s_drag_out), el().drag_out(s_drag_out));
    let (do_e1, do_e2) = (el().drag_out_handler(e_drag_out), el().drag_out_handler(e_drag_out));
    let (do_a1, do_a2) = (el().drag_out_any(a_drag_out), el().drag_out_any(a_drag_out));
    let r_don = do_n1.handlers.drag_out.as_ref().unwrap();
    let r_doe = do_e1.handlers.drag_out.as_ref().unwrap();
    let r_doa = do_a1.handlers.drag_out.as_ref().unwrap();
    assert!(Rc::ptr_eq(r_don, do_n2.handlers.drag_out.as_ref().unwrap()));
    assert!(Rc::ptr_eq(r_doe, do_e2.handlers.drag_out.as_ref().unwrap()));
    assert!(Rc::ptr_eq(r_doa, do_a2.handlers.drag_out.as_ref().unwrap()));
    assert_distinct(&[r_don, r_doe, r_doa]);
    let (an_n1, an_n2) = (el().on_anim_complete(s_anim), el().on_anim_complete(s_anim));
    let (an_e1, an_e2) = (el().on_anim_complete_handler(e_anim), el().on_anim_complete_handler(e_anim));
    let (an_a1, an_a2) = (el().on_anim_complete_any(a_anim), el().on_anim_complete_any(a_anim));
    let r_ann = an_n1.handlers.on_anim_complete.as_ref().unwrap();
    let r_ane = an_e1.handlers.on_anim_complete.as_ref().unwrap();
    let r_ana = an_a1.handlers.on_anim_complete.as_ref().unwrap();
    assert!(Rc::ptr_eq(r_ann, an_n2.handlers.on_anim_complete.as_ref().unwrap()));
    assert!(Rc::ptr_eq(r_ane, an_e2.handlers.on_anim_complete.as_ref().unwrap()));
    assert!(Rc::ptr_eq(r_ana, an_a2.handlers.on_anim_complete.as_ref().unwrap()));
    assert_distinct(&[r_ann, r_ane, r_ana]);
    let gaw1 = el().on_gesture_arena_handler_when(g_allow, g_setup, GestureArenaHandler::new(s_arena));
    let gaw2 = el().on_gesture_arena_handler_when(g_allow, g_setup, GestureArenaHandler::new(s_arena));
    let r_gaw = &gaw1.handlers.gestures.as_ref().unwrap().gesture_arena.as_ref().unwrap().setup;
    assert!(Rc::ptr_eq(r_gaw, &gaw2.handlers.gestures.as_ref().unwrap().gesture_arena.as_ref().unwrap().setup));
    assert!(!Rc::ptr_eq(r_gaw, r_gah_s));
    let cp_s1 = el().chain_on_press(shared_state_only_item);
    let cp_s2 = el().on_press(shared_state_only_item);
    let cp_t1 = el().chain_on_press(shared_tx_item);
    let cp_bg = el().chain_on_background_press(shared_tx_item);
    let cp_md = el().chain_on_middle_press(shared_tx_item);
    let tx_shared = TxHandler::new(shared_tx_item);
    assert!(Rc::ptr_eq(cp_s1.handlers.on_press.as_ref().unwrap(), cp_s2.handlers.on_press.as_ref().unwrap()));
    assert!(Rc::ptr_eq(cp_t1.handlers.on_press.as_ref().unwrap(), &tx_shared.0));
    assert!(Rc::ptr_eq(cp_bg.handlers.on_press.as_ref().unwrap(), &tx_shared.0));
    assert!(Rc::ptr_eq(cp_md.handlers.on_middle_press.as_ref().unwrap(), &tx_shared.0));

    // Sanity-invoke cached handlers
    let mut app = App::default();
    let mut tx = Tx::default();
    st.call(StateAccess::new(States::one(&mut app)), 3, &mut tx);
    assert!(ac_n.call(StateAccess::new(States::one(&mut app)), &mut tx));
    pt_h.call(StateAccess::new(States::one(&mut app)), "ab", &mut tx);
    pc_h.call(StateAccess::new(States::one(&mut app)), &ClipboardContent::new("cde"), &mut tx);
    (r_hv)(States::one(&mut app), &mut tx);
    assert!((r_ku)(States::one(&mut app), &KeyEvent::from(Key::Enter), &mut tx));
    (r_ann)(States::one(&mut app), 5, true, &mut tx);
    assert!((r_don)(StatesRef::one(&app)).is_none());
    drop(scm_b.call(StateRef::new(StatesRef::one(&app))));
    assert_eq!(app.hits, 3 + 1 + 2 + 3 + 1 + 1 + 5);

    // Capturing closures bypass caches (including partial capture in on_gesture_arena_handler_when)
    let cap_hover = |d: usize| el().on_hover(move |s: &mut App| s.hits += d);
    let cap_action = |d: usize| ActionHandler::new(move |s: &mut App, _| { s.hits += d; true });
    let cap_step = |d: usize| StepHandler::new(move |s: &mut App, _, _| s.hits += d);
    let cap_anim = |d: usize| el().on_anim_complete(move |s: &mut App, _, _, _| s.hits += d);
    let cap_drag_action = |d: usize| el().on_drag_action(move |s: &mut App, _, _| s.hits += d);
    let cap_gaw = |ok: bool| el().on_gesture_arena_handler_when(move |_, _| ok, g_setup, GestureArenaHandler::new(s_arena));
    assert!(!Rc::ptr_eq(cap_hover(1).handlers.on_hover.as_ref().unwrap(), cap_hover(1).handlers.on_hover.as_ref().unwrap()));
    assert!(!cap_action(1).ptr_eq(&cap_action(1)));
    assert!(!cap_step(1).ptr_eq(&cap_step(1)));
    assert!(!Rc::ptr_eq(cap_anim(1).handlers.on_anim_complete.as_ref().unwrap(), cap_anim(1).handlers.on_anim_complete.as_ref().unwrap()));
    assert!(!Rc::ptr_eq(cap_drag_action(1).handlers.on_drag_action.as_ref().unwrap(), cap_drag_action(1).handlers.on_drag_action.as_ref().unwrap()));
    assert!(!Rc::ptr_eq(&cap_gaw(true).handlers.gestures.as_ref().unwrap().gesture_arena.as_ref().unwrap().setup, &cap_gaw(true).handlers.gestures.as_ref().unwrap().gesture_arena.as_ref().unwrap().setup));

    // Drop ZSTs bypass caches and drop immediately
    let drop_hover = || { let g = DropZst; el().on_hover(move |_: &mut App| { let _ = &g; }) };
    let drop_action = || { let g = DropZst; ActionHandler::new(move |_: &mut App, _| { let _ = &g; false }) };
    let drop_paste = || { let g = DropZst; PasteHandler::new(move |_: &mut App, _, _| { let _ = &g; }) };
    let drop_smb = || { let g = DropZst; SelectionMenuBuildHandler::new(move |_: &App, _, m| { let _ = &g; m }) };
    let drop_cp = || { let g = DropZst; el().chain_on_press(move |_: &mut App| { let _ = &g; }) };
    let drop_gaw = || { let g = DropZst; el().on_gesture_arena_handler_when(move |_, _| { let _ = &g; true }, g_setup, GestureArenaHandler::new(s_arena)) };
    ZST_DROPS.with(|c| c.set(0));
    {
        let (a, b) = (drop_hover(), drop_hover());
        assert!(!Rc::ptr_eq(a.handlers.on_hover.as_ref().unwrap(), b.handlers.on_hover.as_ref().unwrap()));
        assert!(!drop_action().ptr_eq(&drop_action()));
        assert!(!drop_paste().ptr_eq(&drop_paste()));
        assert!(!drop_smb().ptr_eq(&drop_smb()));
        let (ca, cb) = (drop_cp(), drop_cp());
        assert!(!Rc::ptr_eq(ca.handlers.on_press.as_ref().unwrap(), cb.handlers.on_press.as_ref().unwrap()));
        let (ga, gb) = (drop_gaw(), drop_gaw());
        assert!(!Rc::ptr_eq(&ga.handlers.gestures.as_ref().unwrap().gesture_arena.as_ref().unwrap().setup, &gb.handlers.gestures.as_ref().unwrap().gesture_arena.as_ref().unwrap().setup));
    }
    assert_eq!(ZST_DROPS.with(Cell::get), 12);

    // Populate the remaining original slots so rest() is verified against all 47/47 caches
    fn a_edit(_: StateAccess<'_>) -> Option<&mut TextEdit> { None }
    let _ = (make_drawn_layout_tx(), EditLens::from_erased_opt(a_edit));

    // rest() drains all 47 handler types (including shared overflow capacity) back to (0, 0)
    assert!(all_slot_stats().iter().all(|&(len, _)| len > 0));
    run_thread_rest_hooks();
    assert!(all_slot_stats().iter().all(|&s| s == (0, 0)));
}

#[test]
fn shared_cache_keeps_same_tag_state_fn_disjoint_across_handler_types() {
    struct SharedTag;

    clear_caches();
    let p1 = cached_press::<SharedTag, App, _>((), |()| -> PressFn {
        Rc::new(|_: States<'_>, _: &mut Tx| {})
    });
    let l1 = cached_layout_tx::<SharedTag, App, _>((), |()| -> LayoutTxFn {
        Rc::new(|_: States<'_>, _: [f32; 4], _: &mut Tx| {})
    });
    let p2 = cached_press::<SharedTag, App, _>((), |()| -> PressFn {
        panic!("PressFn entry should hit cache")
    });
    let l2 = cached_layout_tx::<SharedTag, App, _>((), |()| -> LayoutTxFn {
        panic!("LayoutTxFn entry should hit cache")
    });
    assert!(Rc::ptr_eq(&p1, &p2));
    assert!(Rc::ptr_eq(&l1, &l2));
    assert_eq!(press_cache_stats().0, 1);
    assert_eq!(layout_tx_cache_stats().0, 1);
    clear_caches();
}

#[test]
fn shared_cache_init_reentrancy_contention_and_outer_drop() {
    struct Outer;
    struct Inner;
    struct ClearDrop;

    clear_caches();
    let mut entered = false;
    let mut inner_same = false;
    let mut inner_rc: Option<PressFn> = None;
    let outer_rc = cached_press::<Outer, App, _>((), |()| -> PressFn {
        entered = true;
        // Another handler type populates and hits while `Outer` is constructing.
        let layout = cached_layout_tx::<Inner, App, _>((), |()| -> LayoutTxFn {
            Rc::new(|_: States<'_>, _: [f32; 4], _: &mut Tx| {})
        });
        let layout_hit = cached_layout_tx::<Inner, App, _>((), |()| -> LayoutTxFn {
            panic!("inner LayoutTxFn entry should hit cache")
        });
        assert!(Rc::ptr_eq(&layout, &layout_hit));
        // Same-key re-entry wins the cache slot without panicking or double-counting.
        let first = cached_press::<Outer, App, _>((), |()| -> PressFn {
            inner_same = true;
            Rc::new(|_: States<'_>, _: &mut Tx| {})
        });
        inner_rc = Some(first);
        Rc::new(|_: States<'_>, _: &mut Tx| {})
    });
    assert!(entered);
    assert!(inner_same);
    let first = inner_rc.expect("inner init ran");
    assert!(!Rc::ptr_eq(&outer_rc, &first));
    let cached = cached_press::<Outer, App, _>((), |()| -> PressFn {
        panic!("Outer entry should already be cached")
    });
    assert!(Rc::ptr_eq(&cached, &first));
    assert_eq!(press_cache_stats().0, 1);
    assert_eq!(layout_tx_cache_stats().0, 1);

    // Holding the single cache borrow falls back across other handler types and ignores clear.
    let (la, lb) = with_press_cache_borrowed(|| {
        clear_caches();
        (make_drawn_layout_tx(), make_drawn_layout_tx())
    });
    assert!(!Rc::ptr_eq(drawn_of(&la), drawn_of(&lb)));
    assert_eq!(press_cache_stats().0, 1);
    assert_eq!(layout_tx_cache_stats().0, 1);

    // Dropping cached handlers during `clear_caches()` runs strictly outside the `RefCell` borrow.
    struct ReentrantDrop(Rc<Cell<bool>>, Rc<Cell<bool>>);
    impl ReentrantDrop {
        fn touch(&self) {}
    }
    impl Drop for ReentrantDrop {
        fn drop(&mut self) {
            self.0.set(true);
            with_press_cache_borrowed(|| self.1.set(true));
        }
    }
    let dropped = Rc::new(Cell::new(false));
    let unborrowed = Rc::new(Cell::new(false));
    let guard = ReentrantDrop(Rc::clone(&dropped), Rc::clone(&unborrowed));
    let guarded = cached_press::<ClearDrop, App, _>((), move |()| -> PressFn {
        Rc::new(move |_: States<'_>, _: &mut Tx| guard.touch())
    });
    drop(guarded);
    assert!(!dropped.get());
    clear_caches();
    assert!(dropped.get());
    assert!(unborrowed.get());
    assert_eq!(press_cache_stats(), (0, 0));
    assert_eq!(layout_tx_cache_stats(), (0, 0));
}
