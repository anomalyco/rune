//! Deterministic unit and headless `Runtime` tests for #4065:
//! - Single-`Rc` opaque handles for external OS/web file & text drop payloads (`DropFilesHandler`,
//!   `DropFileHandlesHandler`, `DropTextHandler`, `AcceptsDragHandler`) and in-app `DragPayload`
//!   lifecycle/drop callbacks (`DragPayloadHandler`, `DragPreviewHandler`, `AcceptsPayloadHandler`,
//!   `PayloadDragStartHandler`, `PayloadDragEndHandler`, `PayloadHoverHandler`,
//!   `PayloadDropHandler`).
//! - 14 additive zero-allocation `El::*_handler` setters (including `El::draggable_handler`).
//! - `StateRef` / `StateAccess` same-type, two-slot, and mismatch coverage (both checked `cast`
//!   and `new<S>` panic).
//! - Non-generic drop-zone and drag-board components reused across two unrelated runtime state
//!   types.

use std::any::TypeId;
use std::cell::RefCell;
use std::mem::size_of;
use std::path::PathBuf;
use std::rc::Rc;

use crate::app_drag::{alloc_drag_id, reset_global_for_test};
use crate::states::{States, StatesRef};
use crate::{
    AcceptsDragHandler, AcceptsPayloadHandler, Cx, DragPayload, DragPayloadHandler,
    DragPreviewHandler, DropFileHandlesHandler, DropFilesHandler, DropTextHandler, El, Env,
    FileHandle, PayloadDragEndHandler, PayloadDragOutcome, PayloadDragStartHandler,
    PayloadDropHandler, PayloadHover, PayloadHoverHandler, PayloadHoverPhase, PointerEvent,
    Runtime, StateAccess, StateRef, Tx, el,
};

struct AppDragGuard;

impl AppDragGuard {
    fn acquire() -> Self {
        reset_global_for_test();
        Self
    }
}

impl Drop for AppDragGuard {
    fn drop(&mut self) {
        reset_global_for_test();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ItemToken(u32);

fn paths(items: &[&str]) -> Vec<PathBuf> {
    items.iter().map(PathBuf::from).collect()
}

fn sample_pointer(x: f32, y: f32) -> PointerEvent {
    { let mut _v = PointerEvent::default(); _v.x = x; _v.y = y; _v.w = 100.0; _v.h = 80.0; _v.window_x = x; _v.window_y = y; _v }
}

#[test]
fn handles_sizes_reexports_clone_ptr_eq_and_debug() {
    assert_eq!(size_of::<El>(), 160);
    assert!(size_of::<Tx>() <= 400);

    let rc_size = size_of::<Rc<dyn Fn()>>();
    assert_eq!(size_of::<DropFilesHandler>(), rc_size);
    assert_eq!(size_of::<DropFileHandlesHandler>(), rc_size);
    assert_eq!(size_of::<DropTextHandler>(), rc_size);
    assert_eq!(size_of::<AcceptsDragHandler>(), rc_size);
    assert_eq!(size_of::<DragPayloadHandler>(), rc_size);
    assert_eq!(size_of::<DragPreviewHandler>(), rc_size);
    assert_eq!(size_of::<AcceptsPayloadHandler>(), rc_size);
    assert_eq!(size_of::<PayloadDragStartHandler>(), rc_size);
    assert_eq!(size_of::<PayloadDragEndHandler>(), rc_size);
    assert_eq!(size_of::<PayloadHoverHandler>(), rc_size);
    assert_eq!(size_of::<PayloadDropHandler>(), rc_size);

    fn assert_same<A: 'static, B: 'static>() {
        assert_eq!(TypeId::of::<A>(), TypeId::of::<B>());
    }
    assert_same::<crate::el::DropFilesHandler, DropFilesHandler>();
    assert_same::<crate::el::DropFileHandlesHandler, DropFileHandlesHandler>();
    assert_same::<crate::el::DropTextHandler, DropTextHandler>();
    assert_same::<crate::el::AcceptsDragHandler, AcceptsDragHandler>();
    assert_same::<crate::el::DragPayloadHandler, DragPayloadHandler>();
    assert_same::<crate::el::DragPreviewHandler, DragPreviewHandler>();
    assert_same::<crate::el::AcceptsPayloadHandler, AcceptsPayloadHandler>();
    assert_same::<crate::el::PayloadDragStartHandler, PayloadDragStartHandler>();
    assert_same::<crate::el::PayloadDragEndHandler, PayloadDragEndHandler>();
    assert_same::<crate::el::PayloadHoverHandler, PayloadHoverHandler>();
    assert_same::<crate::el::PayloadDropHandler, PayloadDropHandler>();

    let df = DropFilesHandler::any(|_, _| {});
    let dh = DropFileHandlesHandler::any(|_, _| {});
    let dt = DropTextHandler::any(|_, _| {});
    let ad = AcceptsDragHandler::any(|_| true);
    let dp = DragPayloadHandler::any(|| None);
    let pv = DragPreviewHandler::any(el);
    let ap = AcceptsPayloadHandler::any(|_| true);
    let ps = PayloadDragStartHandler::any(|_, _| {});
    let pe = PayloadDragEndHandler::any(|_, _| {});
    let ph = PayloadHoverHandler::any(|_, _| {});
    let pd = PayloadDropHandler::any(|_, _, _| {});

    assert!(df.ptr_eq(&df.clone()) && !df.ptr_eq(&DropFilesHandler::any(|_, _| {})));
    assert!(dh.ptr_eq(&dh.clone()) && !dh.ptr_eq(&DropFileHandlesHandler::any(|_, _| {})));
    assert!(dt.ptr_eq(&dt.clone()) && !dt.ptr_eq(&DropTextHandler::any(|_, _| {})));
    assert!(ad.ptr_eq(&ad.clone()) && !ad.ptr_eq(&AcceptsDragHandler::any(|_| true)));
    assert!(dp.ptr_eq(&dp.clone()) && !dp.ptr_eq(&DragPayloadHandler::any(|| None)));
    assert!(pv.ptr_eq(&pv.clone()) && !pv.ptr_eq(&DragPreviewHandler::any(el)));
    assert!(ap.ptr_eq(&ap.clone()) && !ap.ptr_eq(&AcceptsPayloadHandler::any(|_| true)));
    assert!(ps.ptr_eq(&ps.clone()) && !ps.ptr_eq(&PayloadDragStartHandler::any(|_, _| {})));
    assert!(pe.ptr_eq(&pe.clone()) && !pe.ptr_eq(&PayloadDragEndHandler::any(|_, _| {})));
    assert!(ph.ptr_eq(&ph.clone()) && !ph.ptr_eq(&PayloadHoverHandler::any(|_, _| {})));
    assert!(pd.ptr_eq(&pd.clone()) && !pd.ptr_eq(&PayloadDropHandler::any(|_, _, _| {})));

    assert!(format!("{df:?}").contains("DropFilesHandler"));
    assert!(format!("{dh:?}").contains("DropFileHandlesHandler"));
    assert!(format!("{dt:?}").contains("DropTextHandler"));
    assert!(format!("{ad:?}").contains("AcceptsDragHandler"));
    assert!(format!("{dp:?}").contains("DragPayloadHandler"));
    assert!(format!("{pv:?}").contains("DragPreviewHandler"));
    assert!(format!("{ap:?}").contains("AcceptsPayloadHandler"));
    assert!(format!("{ps:?}").contains("PayloadDragStartHandler"));
    assert!(format!("{pe:?}").contains("PayloadDragEndHandler"));
    assert!(format!("{ph:?}").contains("PayloadHoverHandler"));
    assert!(format!("{pd:?}").contains("PayloadDropHandler"));
}

#[test]
fn setters_move_single_rc_without_extra_allocation() {
    let on_files = DropFilesHandler::any(|_, _| {});
    let on_rej_files = DropFilesHandler::any(|_, _| {});
    let on_handles = DropFileHandlesHandler::any(|_, _| {});
    let on_rej_handles = DropFileHandlesHandler::any(|_, _| {});
    let on_text = DropTextHandler::any(|_, _| {});
    let accepts_drag = AcceptsDragHandler::any(|_| true);

    let on_payload = DragPayloadHandler::any(|| None);
    let on_draggable = DragPayloadHandler::any(|| None);
    let preview = DragPreviewHandler::any(el);
    let on_start = PayloadDragStartHandler::any(|_, _| {});
    let on_end = PayloadDragEndHandler::any(|_, _| {});
    let accepts_payload = AcceptsPayloadHandler::any(|_| true);
    let on_hover = PayloadHoverHandler::any(|_, _| {});
    let on_drop = PayloadDropHandler::any(|_, _, _| {});

    let node = el()
        .on_drop_files_handler(on_files.clone())
        .on_drop_rejected_handler(on_rej_files.clone())
        .on_drop_file_handles_handler(on_handles.clone())
        .on_drop_rejected_file_handles_handler(on_rej_handles.clone())
        .on_drop_text_handler(on_text.clone())
        .accepts_drag_handler(accepts_drag.clone())
        .on_drag_payload_handler(on_payload.clone())
        .drag_preview_handler(preview.clone())
        .on_payload_drag_start_handler(on_start.clone())
        .on_payload_drag_end_handler(on_end.clone())
        .accepts_payload_handler(accepts_payload.clone())
        .on_payload_hover_handler(on_hover.clone())
        .on_payload_drop_handler(on_drop.clone());

    let drop_spec = node.handlers.drop.as_ref().expect("drop spec allocated");
    assert!(Rc::ptr_eq(drop_spec.on_drop.as_ref().expect("on_drop"), &on_files.0));
    assert_eq!(Rc::strong_count(&on_files.0), 2);
    assert!(Rc::ptr_eq(drop_spec.on_reject.as_ref().expect("on_reject"), &on_rej_files.0));
    assert_eq!(Rc::strong_count(&on_rej_files.0), 2);
    assert!(Rc::ptr_eq(drop_spec.on_drop_handles.as_ref().expect("on_drop_handles"), &on_handles.0));
    assert_eq!(Rc::strong_count(&on_handles.0), 2);
    assert!(Rc::ptr_eq(drop_spec.on_reject_handles.as_ref().expect("on_reject_handles"), &on_rej_handles.0));
    assert_eq!(Rc::strong_count(&on_rej_handles.0), 2);
    assert!(Rc::ptr_eq(drop_spec.on_drop_text.as_ref().expect("on_drop_text"), &on_text.0));
    assert_eq!(Rc::strong_count(&on_text.0), 2);
    assert!(Rc::ptr_eq(drop_spec.accepts_drag.as_ref().expect("accepts_drag"), &accepts_drag.0));
    assert_eq!(Rc::strong_count(&accepts_drag.0), 2);

    let drag_spec = node.handlers.app_drag.as_ref().expect("app_drag spec allocated");
    assert!(Rc::ptr_eq(drag_spec.payload.as_ref().expect("payload"), &on_payload.0));
    assert_eq!(Rc::strong_count(&on_payload.0), 2);
    assert!(Rc::ptr_eq(drag_spec.preview_el.as_ref().expect("preview_el"), &preview.0));
    assert_eq!(Rc::strong_count(&preview.0), 2);
    assert!(Rc::ptr_eq(drag_spec.on_start.as_ref().expect("on_start"), &on_start.0));
    assert_eq!(Rc::strong_count(&on_start.0), 2);
    assert!(Rc::ptr_eq(drag_spec.on_end.as_ref().expect("on_end"), &on_end.0));
    assert_eq!(Rc::strong_count(&on_end.0), 2);

    let app_drop = node.handlers.app_drop.as_ref().expect("app_drop spec allocated");
    assert!(Rc::ptr_eq(app_drop.accepts.as_ref().expect("accepts"), &accepts_payload.0));
    assert_eq!(Rc::strong_count(&accepts_payload.0), 2);
    assert!(Rc::ptr_eq(app_drop.on_hover.as_ref().expect("on_hover"), &on_hover.0));
    assert_eq!(Rc::strong_count(&on_hover.0), 2);
    assert!(Rc::ptr_eq(app_drop.drops.untyped().expect("on_drop"), &on_drop.0));
    assert_eq!(Rc::strong_count(&on_drop.0), 2);

    let alias_node = el().draggable_handler(on_draggable.clone());
    let alias_spec = alias_node.handlers.app_drag.as_ref().expect("draggable spec");
    assert!(Rc::ptr_eq(alias_spec.payload.as_ref().expect("alias payload"), &on_draggable.0));
    assert_eq!(Rc::strong_count(&on_draggable.0), 2);
}

#[test]
fn external_drop_handles_new_any_from_erased_and_call() {
    #[derive(Default)]
    struct App {
        allow: bool,
        log: Vec<String>,
    }

    let any_log: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let mut app = App { allow: true, log: Vec::new() };
    let mut tx = Tx::default();
    let sample_paths = paths(&["a.png", "b.jpg"]);
    let sample_handles = vec![FileHandle::from_bytes("doc.txt", b"hi".to_vec())];

    let df_new = DropFilesHandler::new(|s: &mut App, f, _| s.log.push(format!("df:new:{}", f.len())));
    let al = any_log.clone();
    let df_any = DropFilesHandler::any(move |f, _| al.borrow_mut().push(format!("df:any:{}", f.len())));
    let df_composed = {
        let inner = df_new.clone();
        DropFilesHandler::from_erased(move |mut s, f, tx| {
            inner.call(s.reborrow(), f, tx);
            s.downcast::<App>().log.push("df:after".into());
        })
    };
    df_any.call(StateAccess::new(States::one(&mut app)), &sample_paths, &mut tx);
    df_composed.call(StateAccess::new(States::one(&mut app)), &sample_paths, &mut tx);

    let dh_new = DropFileHandlesHandler::new(|s: &mut App, h, _| {
        s.log.push(format!("dh:new:{}", h[0].name()));
    });
    let al = any_log.clone();
    let dh_any = DropFileHandlesHandler::any(move |h, _| {
        al.borrow_mut().push(format!("dh:any:{}", h.len()));
    });
    let dh_erased = DropFileHandlesHandler::from_erased(|s, h, _| {
        s.downcast::<App>().log.push(format!("dh:erased:{}", h[0].name()));
    });
    dh_new.call(StateAccess::new(States::one(&mut app)), &sample_handles, &mut tx);
    dh_any.call(StateAccess::new(States::one(&mut app)), &sample_handles, &mut tx);
    dh_erased.call(StateAccess::new(States::one(&mut app)), &sample_handles, &mut tx);

    let dt_new = DropTextHandler::new(|s: &mut App, t, _| s.log.push(format!("dt:new:{t}")));
    let al = any_log.clone();
    let dt_any = DropTextHandler::any(move |t, _| al.borrow_mut().push(format!("dt:any:{t}")));
    let dt_erased = DropTextHandler::from_erased(|s, t, _| {
        s.downcast::<App>().log.push(format!("dt:erased:{t}"));
    });
    dt_new.call(StateAccess::new(States::one(&mut app)), "hello", &mut tx);
    dt_any.call(StateAccess::new(States::one(&mut app)), "world", &mut tx);
    dt_erased.call(StateAccess::new(States::one(&mut app)), "rune", &mut tx);

    let ad_new = AcceptsDragHandler::new(|s: &App, p| s.allow && p.len() == 2);
    let ad_any = AcceptsDragHandler::any(|p| !p.is_empty());
    let ad_composed = {
        let a = ad_new.clone();
        AcceptsDragHandler::from_erased(move |s, p| {
            // StateRef is Copy: inspect state twice without reborrowing.
            a.call(s, p) && s.downcast::<App>().allow
        })
    };
    let sref = StateRef::new(StatesRef::one(&app));
    assert!(ad_new.call(sref, &sample_paths));
    assert!(ad_any.call(sref, &sample_paths));
    assert!(!ad_any.call(sref, &[]));
    assert!(ad_composed.call(sref, &sample_paths));

    app.allow = false;
    assert!(!ad_composed.call(StateRef::new(StatesRef::one(&app)), &sample_paths));

    assert_eq!(
        app.log,
        vec![
            "df:new:2",
            "df:after",
            "dh:new:doc.txt",
            "dh:erased:doc.txt",
            "dt:new:hello",
            "dt:erased:rune",
        ]
    );
    assert_eq!(*any_log.borrow(), vec!["df:any:2", "dh:any:1", "dt:any:world"]);
}

#[test]
fn app_drag_handles_new_any_from_erased_and_call() {
    struct Host {
        prefix: &'static str,
    }
    #[derive(Default)]
    struct Stage {
        token: u32,
        accept: bool,
        log: Vec<String>,
    }

    let any_log: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let mut host = Host { prefix: "host" };
    let mut stage = Stage { token: 42, accept: true, log: Vec::new() };
    let mut tx = Tx::default();
    let payload = DragPayload::new(ItemToken(42));
    let pt = sample_pointer(12.0, 34.0);
    let hover = PayloadHover::new(alloc_drag_id(), PayloadHoverPhase::Enter, Some(pt), payload.clone());

    let dp_new = DragPayloadHandler::new(|s: &Stage| Some(DragPayload::new(ItemToken(s.token))));
    let dp_any = DragPayloadHandler::any(|| Some(DragPayload::new(ItemToken(99))));
    let dp_erased = DragPayloadHandler::from_erased(|s| {
        let _host = s.downcast::<Host>().prefix;
        s.cast::<Stage>().map(|st| DragPayload::new(ItemToken(st.token + 1)))
    });
    let sref = StateRef::new(StatesRef::two(&host, &stage));
    assert_eq!(dp_new.call(sref).and_then(|p| p.downcast_ref::<ItemToken>().copied()), Some(ItemToken(42)));
    assert_eq!(dp_any.call(sref).and_then(|p| p.downcast_ref::<ItemToken>().copied()), Some(ItemToken(99)));
    assert_eq!(dp_erased.call(sref).and_then(|p| p.downcast_ref::<ItemToken>().copied()), Some(ItemToken(43)));

    let pv_new = DragPreviewHandler::new(|s: &Stage| el().key(format!("tok-{}", s.token)));
    let pv_any = DragPreviewHandler::any(|| el().key("any-pv"));
    let pv_erased = DragPreviewHandler::from_erased(|s| {
        el().key(format!("{}-{}", s.downcast::<Host>().prefix, s.downcast::<Stage>().token))
    });
    assert_eq!(pv_new.call(sref).key.as_deref(), Some("tok-42"));
    assert_eq!(pv_any.call(sref).key.as_deref(), Some("any-pv"));
    assert_eq!(pv_erased.call(sref).key.as_deref(), Some("host-42"));

    let ap_new = AcceptsPayloadHandler::new(|s: &Stage, p| {
        s.accept && p.downcast_ref::<ItemToken>() == Some(&ItemToken(42))
    });
    let ap_any = AcceptsPayloadHandler::any(|p| p.is::<ItemToken>());
    let ap_erased = AcceptsPayloadHandler::from_erased(|s, p| {
        s.cast::<Stage>().is_some_and(|st| st.accept) && p.is::<ItemToken>()
    });
    assert!(ap_new.call(sref, &payload));
    assert!(ap_any.call(sref, &payload));
    assert!(ap_erased.call(sref, &payload));

    let ps_new = PayloadDragStartHandler::new(|s: &mut Stage, p, _| {
        s.log.push(format!("start:{}", p.downcast_ref::<ItemToken>().expect("tok").0));
    });
    let al = any_log.clone();
    let ps_any = PayloadDragStartHandler::any(move |p, _| {
        al.borrow_mut().push(format!("start:any:{}", p.is::<ItemToken>()));
    });
    let ps_erased = PayloadDragStartHandler::from_erased(move |mut s, p, tx| {
        let pfx = s.reborrow().downcast::<Host>().prefix;
        ps_new.call(s.reborrow(), p, tx);
        s.downcast::<Stage>().log.push(format!("start:{pfx}"));
    });
    ps_any.call(StateAccess::new(States::two(&mut host, &mut stage)), &payload, &mut tx);
    ps_erased.call(StateAccess::new(States::two(&mut host, &mut stage)), &payload, &mut tx);

    let pe_new = PayloadDragEndHandler::new(|s: &mut Stage, o, _| s.log.push(format!("end:{o:?}")));
    let al = any_log.clone();
    let pe_any = PayloadDragEndHandler::any(move |o, _| al.borrow_mut().push(format!("end:{o:?}")));
    let pe_erased = PayloadDragEndHandler::from_erased(|s, o, _| {
        s.downcast::<Stage>().log.push(format!("end:erased:{o:?}"));
    });
    pe_new.call(StateAccess::new(States::two(&mut host, &mut stage)), PayloadDragOutcome::Dropped, &mut tx);
    pe_any.call(StateAccess::new(States::two(&mut host, &mut stage)), PayloadDragOutcome::Escaped, &mut tx);
    pe_erased.call(StateAccess::new(States::two(&mut host, &mut stage)), PayloadDragOutcome::Cancelled, &mut tx);

    let ph_new = PayloadHoverHandler::new(|s: &mut Stage, h, _| s.log.push(format!("hover:{:?}", h.phase())));
    let al = any_log.clone();
    let ph_any = PayloadHoverHandler::any(move |h, _| al.borrow_mut().push(format!("hover:{:?}", h.phase())));
    let ph_erased = PayloadHoverHandler::from_erased(|s, h, _| {
        s.downcast::<Stage>().log.push(format!("hover:erased:{:?}", h.phase()));
    });
    ph_new.call(StateAccess::new(States::two(&mut host, &mut stage)), &hover, &mut tx);
    ph_any.call(StateAccess::new(States::two(&mut host, &mut stage)), &hover, &mut tx);
    ph_erased.call(StateAccess::new(States::two(&mut host, &mut stage)), &hover, &mut tx);

    let pd_new = PayloadDropHandler::new(|s: &mut Stage, p, pt, _| {
        s.log.push(format!("drop:{}:{:.0},{:.0}", p.downcast_ref::<ItemToken>().expect("tok").0, pt.x, pt.y));
    });
    let al = any_log.clone();
    let pd_any = PayloadDropHandler::any(move |_, pt, _| {
        al.borrow_mut().push(format!("drop:{:.0}", pt.x));
    });
    let pd_erased = PayloadDropHandler::from_erased(|s, p, pt, _| {
        s.downcast::<Stage>().log.push(format!("drop:erased:{}:{:.0}", p.is::<ItemToken>(), pt.y));
    });
    pd_new.call(StateAccess::new(States::two(&mut host, &mut stage)), &payload, pt, &mut tx);
    pd_any.call(StateAccess::new(States::two(&mut host, &mut stage)), &payload, pt, &mut tx);
    pd_erased.call(StateAccess::new(States::two(&mut host, &mut stage)), &payload, pt, &mut tx);

    assert_eq!(
        stage.log,
        vec![
            "start:42",
            "start:host",
            "end:Dropped",
            "end:erased:Cancelled",
            "hover:Enter",
            "hover:erased:Enter",
            "drop:42:12,34",
            "drop:erased:true:34",
        ]
    );
    assert_eq!(*any_log.borrow(), vec!["start:any:true", "end:Escaped", "hover:Enter", "drop:12"]);
}

#[test]
fn state_ref_and_state_access_cast_handle_mismatch_without_panic() {
    struct Expected {
        id: u32,
        hits: usize,
    }
    struct WrongState;

    let accepts_drag = AcceptsDragHandler::from_erased(|s, _| s.cast::<Expected>().is_some());
    let drag_payload = DragPayloadHandler::from_erased(|s| {
        s.cast::<Expected>().map(|e| DragPayload::new(ItemToken(e.id)))
    });
    let drag_preview = DragPreviewHandler::from_erased(|s| match s.cast::<Expected>() {
        Some(e) => el().key(format!("ok-{}", e.id)),
        None => el().key("fallback"),
    });
    let accepts_payload = AcceptsPayloadHandler::from_erased(|s, _| s.cast::<Expected>().is_some());
    let on_files = DropFilesHandler::from_erased(|s, _, _| {
        if let Some(e) = s.cast::<Expected>() {
            e.hits += 1;
        }
    });
    let on_drop = PayloadDropHandler::from_erased(|s, _, _, _| {
        if let Some(e) = s.cast::<Expected>() {
            e.hits += 10;
        }
    });

    let mut wrong = WrongState;
    let mut expected = Expected { id: 7, hits: 0 };
    let mut tx = Tx::default();
    let payload = DragPayload::new(ItemToken(7));
    let p = paths(&["x.png"]);

    let wrong_ref = StateRef::new(StatesRef::one(&wrong));
    assert!(!accepts_drag.call(wrong_ref, &p));
    assert!(drag_payload.call(wrong_ref).is_none());
    assert_eq!(drag_preview.call(wrong_ref).key.as_deref(), Some("fallback"));
    assert!(!accepts_payload.call(wrong_ref, &payload));
    on_files.call(StateAccess::new(States::one(&mut wrong)), &p, &mut tx);
    on_drop.call(StateAccess::new(States::one(&mut wrong)), &payload, sample_pointer(0.0, 0.0), &mut tx);
    assert_eq!(expected.hits, 0);

    let ok_ref = StateRef::new(StatesRef::one(&expected));
    assert!(accepts_drag.call(ok_ref, &p));
    assert_eq!(
        drag_payload.call(ok_ref).and_then(|v| v.downcast_ref::<ItemToken>().copied()),
        Some(ItemToken(7))
    );
    assert_eq!(drag_preview.call(ok_ref).key.as_deref(), Some("ok-7"));
    assert!(accepts_payload.call(ok_ref, &payload));

    let two_ref = StateRef::new(StatesRef::two(&wrong, &expected));
    assert!(accepts_drag.call(two_ref, &p));
    assert_eq!(drag_preview.call(two_ref).key.as_deref(), Some("ok-7"));
    on_files.call(StateAccess::new(States::two(&mut wrong, &mut expected)), &p, &mut tx);
    on_drop.call(
        StateAccess::new(States::two(&mut wrong, &mut expected)),
        &payload,
        sample_pointer(1.0, 2.0),
        &mut tx,
    );
    assert_eq!(expected.hits, 11);
}

#[test]
#[should_panic(expected = "handler registered for a different state type than the app's")]
fn accepts_drag_handler_new_panics_on_state_mismatch() {
    struct A;
    struct B;
    let h = AcceptsDragHandler::new(|_: &A, _| true);
    let b = B;
    assert!(!h.call(StateRef::new(StatesRef::one(&b)), &[]));
}

#[test]
#[should_panic(expected = "handler registered for a different state type than the app's")]
fn drag_payload_handler_new_panics_on_state_mismatch() {
    struct A;
    struct B;
    let h = DragPayloadHandler::new(|_: &A| None);
    let b = B;
    assert!(h.call(StateRef::new(StatesRef::one(&b))).is_none());
}

#[test]
#[should_panic(expected = "handler registered for a different state type than the app's")]
fn drag_preview_handler_new_panics_on_state_mismatch() {
    struct A;
    struct B;
    let h = DragPreviewHandler::new(|_: &A| el());
    let b = B;
    assert_eq!(h.call(StateRef::new(StatesRef::one(&b))).key.as_deref(), None);
}

#[test]
#[should_panic(expected = "handler registered for a different state type than the app's")]
fn accepts_payload_handler_new_panics_on_state_mismatch() {
    struct A;
    struct B;
    let h = AcceptsPayloadHandler::new(|_: &A, _| true);
    let b = B;
    let payload = DragPayload::new(ItemToken(1));
    assert!(!h.call(StateRef::new(StatesRef::one(&b)), &payload));
}

#[test]
#[should_panic(expected = "handler registered for a different state type than the app's")]
fn drop_files_handler_new_panics_on_state_mismatch() {
    struct A;
    struct B;
    let h = DropFilesHandler::new(|_: &mut A, _, _| {});
    let mut b = B;
    let mut tx = Tx::default();
    h.call(StateAccess::new(States::one(&mut b)), &[], &mut tx);
}

#[test]
#[should_panic(expected = "handler registered for a different state type than the app's")]
fn payload_drop_handler_new_panics_on_state_mismatch() {
    struct A;
    struct B;
    let h = PayloadDropHandler::new(|_: &mut A, _, _, _| {});
    let mut b = B;
    let mut tx = Tx::default();
    let payload = DragPayload::new(ItemToken(1));
    h.call(StateAccess::new(States::one(&mut b)), &payload, sample_pointer(0.0, 0.0), &mut tx);
}

// ── Non-generic drop-zone component across two unrelated Runtime state types ────────────────

struct DropZoneProps {
    accepts_drag: AcceptsDragHandler,
    on_files: DropFilesHandler,
    on_rejected_files: DropFilesHandler,
    on_handles: DropFileHandlesHandler,
    on_rejected_handles: DropFileHandlesHandler,
    on_text: DropTextHandler,
}

fn non_generic_drop_zone(props: DropZoneProps) -> El {
    el().key("drop-zone")
        .size(200.0, 120.0)
        .accepts_extensions(&["png"])
        .accepts_drag_handler(props.accepts_drag)
        .on_drop_files_handler(props.on_files)
        .on_drop_rejected_handler(props.on_rejected_files)
        .on_drop_file_handles_handler(props.on_handles)
        .on_drop_rejected_file_handles_handler(props.on_rejected_handles)
        .on_drop_text_handler(props.on_text)
}

#[derive(Default)]
struct DropAlpha {
    locked: bool,
    accepted_paths: Vec<PathBuf>,
    rejected_paths: Vec<PathBuf>,
    accepted_handles: Vec<String>,
    rejected_handles: Vec<String>,
    texts: Vec<String>,
}

#[derive(Default)]
struct DropBeta {
    label: String,
    accepted_count: usize,
    rejected_count: usize,
    handle_names: Vec<String>,
    rejected_handle_names: Vec<String>,
    last_text: Option<String>,
}

fn drop_alpha_view(_s: &DropAlpha, _cx: &mut Cx<DropAlpha>) -> El {
    non_generic_drop_zone(DropZoneProps {
        accepts_drag: AcceptsDragHandler::new(|s: &DropAlpha, p| !s.locked && p.len() <= 3),
        on_files: DropFilesHandler::new(|s: &mut DropAlpha, f, _| {
            s.accepted_paths.extend_from_slice(f);
        }),
        on_rejected_files: DropFilesHandler::new(|s: &mut DropAlpha, f, _| {
            s.rejected_paths.extend_from_slice(f);
        }),
        on_handles: DropFileHandlesHandler::new(|s: &mut DropAlpha, h, _| {
            s.accepted_handles.extend(h.iter().map(|f| f.name().to_owned()));
        }),
        on_rejected_handles: DropFileHandlesHandler::new(|s: &mut DropAlpha, h, _| {
            s.rejected_handles.extend(h.iter().map(|f| f.name().to_owned()));
        }),
        on_text: DropTextHandler::new(|s: &mut DropAlpha, t, _| s.texts.push(t.to_owned())),
    })
}

fn drop_beta_view(_s: &DropBeta, _cx: &mut Cx<DropBeta>) -> El {
    non_generic_drop_zone(DropZoneProps {
        accepts_drag: AcceptsDragHandler::from_erased(|s, _| {
            s.cast::<DropBeta>().is_some_and(|b| !b.label.is_empty())
        }),
        on_files: DropFilesHandler::new(|s: &mut DropBeta, f, _| s.accepted_count += f.len()),
        on_rejected_files: DropFilesHandler::new(|s: &mut DropBeta, f, _| {
            s.rejected_count += f.len();
        }),
        on_handles: DropFileHandlesHandler::new(|s: &mut DropBeta, h, _| {
            s.handle_names.extend(h.iter().map(|f| f.name().to_owned()));
        }),
        on_rejected_handles: DropFileHandlesHandler::new(|s: &mut DropBeta, h, _| {
            s.rejected_handle_names.extend(h.iter().map(|f| f.name().to_owned()));
        }),
        on_text: DropTextHandler::new(|s: &mut DropBeta, t, _| s.last_text = Some(t.to_owned())),
    })
}

#[test]
fn non_generic_external_drop_zone_works_across_two_unrelated_state_types() {
    let mut rt_a = Runtime::new(
        DropAlpha { locked: true, ..Default::default() },
        drop_alpha_view,
        (240.0, 160.0),
        Env::new(true, 1.0),
    );
    rt_a.frame(0.0);

    // Locked state: accepts_drag_handler refuses whole drag; on_drop_rejected_handler claims it.
    rt_a.drag_files(paths(&["a.png"]), Some((40.0, 40.0)));
    rt_a.drop_files(paths(&["a.png"]), Some((40.0, 40.0)));
    rt_a.frame(1.0 / 60.0);
    assert!(rt_a.state.accepted_paths.is_empty());
    assert_eq!(rt_a.state.rejected_paths, paths(&["a.png"]));
    assert_eq!(rt_a.state.rejected_handles, vec!["a.png"]);

    // Unlock: mixed path drop splits accepted .png and rejected .txt across both path and handle
    // callbacks (desktop path drops dual-deliver to on_drop_file_handles_handler).
    rt_a.update(|s, _| {
        s.locked = false;
        s.rejected_paths.clear();
        s.rejected_handles.clear();
    });
    rt_a.frame(2.0 / 60.0);
    rt_a.drag_files(paths(&["ok.png", "bad.txt"]), Some((40.0, 40.0)));
    rt_a.drop_files(paths(&["ok.png", "bad.txt"]), Some((40.0, 40.0)));
    rt_a.frame(3.0 / 60.0);
    assert_eq!(rt_a.state.accepted_paths, paths(&["ok.png"]));
    assert_eq!(rt_a.state.rejected_paths, paths(&["bad.txt"]));
    assert_eq!(rt_a.state.accepted_handles, vec!["ok.png"]);
    assert_eq!(rt_a.state.rejected_handles, vec!["bad.txt"]);

    // Cross-target memory-backed FileHandle mixed drop splits accepted and rejected handles.
    let png = FileHandle::from_bytes("shot.png", b"PNG".to_vec());
    let pdf = FileHandle::from_bytes("spec.pdf", b"PDF".to_vec());
    rt_a.drop_file_handles(vec![png, pdf], Some((40.0, 40.0)));
    rt_a.frame(4.0 / 60.0);
    assert!(rt_a.core_mut().take_last_drop_claimed());
    assert_eq!(rt_a.state.accepted_handles, vec!["ok.png", "shot.png"]);
    assert_eq!(rt_a.state.rejected_handles, vec!["bad.txt", "spec.pdf"]);

    // Plain-text drop is not blocked by accepts_extensions(&["png"]).
    rt_a.drag_text(Some((40.0, 40.0)));
    rt_a.frame(5.0 / 60.0);
    rt_a.drop_text("copied snippet", Some((40.0, 40.0)));
    rt_a.frame(6.0 / 60.0);
    assert!(rt_a.core_mut().take_last_drop_claimed());
    assert_eq!(rt_a.state.texts, vec!["copied snippet"]);

    // Second completely unrelated runtime state type drives the exact same non-generic builder.
    let mut rt_b = Runtime::new(
        DropBeta { label: "inbox".into(), ..Default::default() },
        drop_beta_view,
        (240.0, 160.0),
        Env::new(true, 1.0),
    );
    rt_b.frame(0.0);
    rt_b.drop_files(paths(&["1.png", "2.png", "3.md"]), Some((50.0, 50.0)));
    rt_b.frame(1.0 / 60.0);
    assert_eq!(rt_b.state.accepted_count, 2);
    assert_eq!(rt_b.state.rejected_count, 1);
    assert_eq!(rt_b.state.handle_names, vec!["1.png", "2.png"]);
    assert_eq!(rt_b.state.rejected_handle_names, vec!["3.md"]);

    rt_b.drop_file_handles(
        vec![
            FileHandle::from_bytes("icon.png", b"I".to_vec()),
            FileHandle::from_bytes("notes.md", b"N".to_vec()),
        ],
        Some((50.0, 50.0)),
    );
    rt_b.frame(2.0 / 60.0);
    assert_eq!(rt_b.state.handle_names, vec!["1.png", "2.png", "icon.png"]);
    assert_eq!(rt_b.state.rejected_handle_names, vec!["3.md", "notes.md"]);

    rt_b.drop_text("beta note", Some((50.0, 50.0)));
    rt_b.frame(3.0 / 60.0);
    assert_eq!(rt_b.state.last_text.as_deref(), Some("beta note"));
}

// ── Non-generic in-app DragPayload board across two unrelated Runtime state types ───────────

struct DragBoardProps {
    src_payload: DragPayloadHandler,
    alias_payload: DragPayloadHandler,
    preview: DragPreviewHandler,
    on_start: PayloadDragStartHandler,
    on_end: PayloadDragEndHandler,
    accepts: AcceptsPayloadHandler,
    on_hover: PayloadHoverHandler,
    on_drop: PayloadDropHandler,
}

fn non_generic_drag_board(props: DragBoardProps) -> El {
    let src = el()
        .key("src")
        .absolute(10.0, 10.0)
        .size(80.0, 40.0)
        .on_drag_payload_handler(props.src_payload)
        .drag_preview_handler(props.preview)
        .on_payload_drag_start_handler(props.on_start.clone())
        .on_payload_drag_end_handler(props.on_end.clone());

    let alias_src = el()
        .key("alias-src")
        .absolute(10.0, 70.0)
        .size(80.0, 40.0)
        .draggable_handler(props.alias_payload)
        .on_payload_drag_start_handler(props.on_start)
        .on_payload_drag_end_handler(props.on_end);

    let target = el()
        .key("target")
        .absolute(150.0, 20.0)
        .size(120.0, 100.0)
        .accepts_payload_handler(props.accepts)
        .on_payload_hover_handler(props.on_hover)
        .on_payload_drop_handler(props.on_drop);

    el().key("board").size(320.0, 200.0).child(src).child(alias_src).child(target)
}

#[derive(Default)]
struct BoardAlpha {
    allow_drop: bool,
    preview_w: f32,
    starts: Vec<u32>,
    hovers: Vec<(PayloadHoverPhase, Option<(f32, f32)>, u32)>,
    drops: Vec<(u32, (f32, f32))>,
    ends: Vec<PayloadDragOutcome>,
}

#[derive(Default)]
struct BoardBeta {
    card_id: u32,
    dropped_ids: Vec<u32>,
    outcomes: Vec<PayloadDragOutcome>,
}

fn board_alpha_view(_s: &BoardAlpha, _cx: &mut Cx<BoardAlpha>) -> El {
    non_generic_drag_board(DragBoardProps {
        src_payload: DragPayloadHandler::new(|_: &BoardAlpha| Some(DragPayload::new(ItemToken(11)))),
        alias_payload: DragPayloadHandler::any(|| Some(DragPayload::new(ItemToken(22)))),
        preview: DragPreviewHandler::new(|s: &BoardAlpha| el().size(s.preview_w, 24.0)),
        on_start: PayloadDragStartHandler::new(|s: &mut BoardAlpha, p, _| {
            if let Some(tok) = p.downcast_ref::<ItemToken>() {
                s.starts.push(tok.0);
            }
        }),
        on_end: PayloadDragEndHandler::new(|s: &mut BoardAlpha, outcome, _| {
            s.ends.push(outcome);
        }),
        accepts: AcceptsPayloadHandler::new(|s: &BoardAlpha, p| {
            s.allow_drop && p.is::<ItemToken>()
        }),
        on_hover: PayloadHoverHandler::new(|s: &mut BoardAlpha, h, _| {
            let id = h.payload().downcast_ref::<ItemToken>().expect("tok").0;
            s.hovers.push((h.phase(), h.point().map(|p| (p.x, p.y)), id));
        }),
        on_drop: PayloadDropHandler::new(|s: &mut BoardAlpha, p, pt, _| {
            let id = p.downcast_ref::<ItemToken>().expect("tok").0;
            s.drops.push((id, (pt.x, pt.y)));
        }),
    })
}

fn board_beta_view(_s: &BoardBeta, _cx: &mut Cx<BoardBeta>) -> El {
    non_generic_drag_board(DragBoardProps {
        src_payload: DragPayloadHandler::from_erased(|s| {
            s.cast::<BoardBeta>().map(|b| DragPayload::new(ItemToken(b.card_id)))
        }),
        alias_payload: DragPayloadHandler::new(|s: &BoardBeta| {
            Some(DragPayload::new(ItemToken(s.card_id + 100)))
        }),
        preview: DragPreviewHandler::any(|| el().size(64.0, 20.0)),
        on_start: PayloadDragStartHandler::any(|_, _| {}),
        on_end: PayloadDragEndHandler::new(|s: &mut BoardBeta, o, _| s.outcomes.push(o)),
        accepts: AcceptsPayloadHandler::any(|p| p.is::<ItemToken>()),
        on_hover: PayloadHoverHandler::any(|_, _| {}),
        on_drop: PayloadDropHandler::new(|s: &mut BoardBeta, p, _, _| {
            if let Some(tok) = p.downcast_ref::<ItemToken>() {
                s.dropped_ids.push(tok.0);
            }
        }),
    })
}

#[test]
fn non_generic_app_drag_board_works_across_two_unrelated_state_types() {
    let _guard = AppDragGuard::acquire();

    let mut rt_a = Runtime::new(
        BoardAlpha { allow_drop: false, preview_w: 112.0, ..Default::default() },
        board_alpha_view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_a.frame(0.0);

    // 1. With allow_drop == false, accepts_payload_handler blocks hover and drop.
    rt_a.pointer_down(30.0, 25.0);
    rt_a.pointer_move(60.0, 25.0);
    rt_a.frame(1.0 / 60.0);
    assert!(rt_a.is_app_dragging());
    let pv_rect = rt_a.app_drag_preview_rect().expect("custom erased drag preview rendered");
    assert!((pv_rect[2] - 112.0).abs() < 0.5 && (pv_rect[3] - 24.0).abs() < 0.5);

    rt_a.pointer_move(180.0, 50.0);
    rt_a.frame(2.0 / 60.0);
    assert_eq!(rt_a.app_drag_hovered(), None);
    rt_a.pointer_up(180.0, 50.0);
    rt_a.frame(3.0 / 60.0);
    assert!(rt_a.state.hovers.is_empty());
    assert!(rt_a.state.drops.is_empty());
    assert_eq!(rt_a.state.starts, vec![11]);
    assert_eq!(rt_a.state.ends, vec![PayloadDragOutcome::Cancelled]);
    assert_eq!(rt_a.app_drag_preview_rect(), None);

    // 2. Enable allow_drop: full Enter -> Over -> Leave -> Drop -> Dropped lifecycle.
    rt_a.update(|s, _| {
        s.allow_drop = true;
        s.starts.clear();
        s.ends.clear();
    });
    rt_a.frame(4.0 / 60.0);
    rt_a.pointer_down(30.0, 25.0);
    rt_a.pointer_move(60.0, 25.0);
    rt_a.frame(5.0 / 60.0);
    rt_a.pointer_move(175.0, 55.0);
    rt_a.frame(6.0 / 60.0);
    assert_eq!(rt_a.app_drag_hovered().as_deref(), Some("target"));
    rt_a.pointer_move(190.0, 65.0);
    rt_a.frame(7.0 / 60.0);
    rt_a.pointer_up(195.0, 70.0);
    rt_a.frame(8.0 / 60.0);
    assert!(!rt_a.is_app_dragging());
    assert_eq!(rt_a.state.starts, vec![11]);
    assert_eq!(
        rt_a.state.hovers,
        vec![
            (PayloadHoverPhase::Enter, Some((25.0, 35.0)), 11),
            (PayloadHoverPhase::Over, Some((40.0, 45.0)), 11),
            (PayloadHoverPhase::Leave, None, 11),
        ]
    );
    assert_eq!(rt_a.state.drops, vec![(11, (45.0, 50.0))]);
    assert_eq!(rt_a.state.ends, vec![PayloadDragOutcome::Dropped]);

    // 3. draggable_handler alias on second source drops payload 22.
    rt_a.pointer_down(30.0, 85.0);
    rt_a.pointer_move(60.0, 85.0);
    rt_a.frame(9.0 / 60.0);
    rt_a.pointer_move(170.0, 60.0);
    rt_a.frame(10.0 / 60.0);
    rt_a.pointer_up(170.0, 60.0);
    rt_a.frame(11.0 / 60.0);
    assert_eq!(rt_a.state.drops.last().copied(), Some((22, (20.0, 40.0))));

    // 4. Second unrelated Runtime state type reuses the exact same non-generic drag board.
    let mut rt_b = Runtime::new(
        BoardBeta { card_id: 7, ..Default::default() },
        board_beta_view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_b.frame(0.0);
    rt_b.pointer_down(30.0, 25.0);
    rt_b.pointer_move(60.0, 25.0);
    rt_b.frame(1.0 / 60.0);
    let pv_b = rt_b.app_drag_preview_rect().expect("beta preview rendered");
    assert!((pv_b[2] - 64.0).abs() < 0.5 && (pv_b[3] - 20.0).abs() < 0.5);
    rt_b.pointer_move(200.0, 60.0);
    rt_b.frame(2.0 / 60.0);
    rt_b.pointer_up(200.0, 60.0);
    rt_b.frame(3.0 / 60.0);
    assert_eq!(rt_b.state.dropped_ids, vec![7]);
    assert_eq!(rt_b.state.outcomes, vec![PayloadDragOutcome::Dropped]);
}
