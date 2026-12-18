//! Unit tests for UIA `ITextRangeProvider` spelling annotations (both `TextRun` and shared
//! `crate::long_text`), visual line expansion, and UIA headings / landmarks.

use core::ffi::c_void;
use core::mem::ManuallyDrop;
use core::ptr;
use core::sync::atomic::AtomicU32;
use std::sync::Arc;

use rune_core::com::{
    BStr, ComInterface, ComPtr, ComServer, Guid, HResult, IUnknown, SafeArray, Variant as ComVariant,
    iunknown_vtbl_for_slot,
};
use rune_win32::Win32::{
    System::{
        Com::SAFEARRAY,
        Ole::{SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayPutElement},
        Variant::{VARIANT, VT_ARRAY, VT_BSTR, VT_EMPTY, VT_I4, VT_UNKNOWN},
    },
    UI::Accessibility::*,
};
use rune_win32::core::{BOOL, BSTR};

use super::com::{
    IRawElementProviderSimple, ITextProvider, ITextRangeProvider, ITextRangeProviderVtbl,
    test_client,
};
use super::util::reserved_mixed_attribute_value;

use crate::text::WeakPosition;
use crate::{
    A11yTree, ActionRequest, BridgeChangeHandler, ChangeFlags, Node, NodeId, NodeRef, Rect, Role,
    TextSelection, TreeId, TreeInfo, TreeUpdate, UpdateKind,
};

use super::context::{ActionHandlerNoMut, Context, WindowHandle};
use super::changes::is_bounds_or_transform_only;
use super::text::PlatformRange;
use super::util::{MAX_POOLED_BUFFERS, MAX_RETAINED_SCRATCH_CAPACITY, StringBuffer};
use super::wrapper::NodeWrapper;

struct DummyActionHandler;

impl ActionHandlerNoMut for DummyActionHandler {
    fn do_action(&self, _request: ActionRequest) {}
}

fn make_context(nodes: Vec<(NodeId, Node)>) -> Arc<Context> {
    let tree = A11yTree::new(
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        false,
    );
    Context::new(
        WindowHandle(ptr::null_mut()),
        tree,
        Arc::new(DummyActionHandler),
        false,
    )
}

fn read_annotation_ids(val: &ComVariant) -> Vec<i32> {
    assert_eq!(val.vt(), VT_ARRAY | VT_I4);
    // SAFETY: `vt()` was verified to be `VT_ARRAY | VT_I4`.
    let sa = unsafe { val.as_raw().Anonymous.Anonymous.Anonymous.parray };
    assert!(!sa.is_null());
    let (mut lb, mut ub) = (0i32, -1i32);
    // SAFETY: `sa` is a 1D `VT_I4` SAFEARRAY owned by `val`.
    HResult(unsafe { SafeArrayGetLBound(sa, 1, &mut lb) }).ok().unwrap();
    // SAFETY: `sa` is a 1D `VT_I4` SAFEARRAY owned by `val`.
    HResult(unsafe { SafeArrayGetUBound(sa, 1, &mut ub) }).ok().unwrap();
    let mut out = Vec::new();
    for i in lb..=ub {
        let mut item = 0i32;
        // SAFETY: `i` is in `[lb, ub]` and `item` matches `VT_I4`.
        HResult(unsafe { SafeArrayGetElement(sa, &i, ptr::from_mut(&mut item).cast()) }).ok().unwrap();
        out.push(item);
    }
    out
}

fn assert_mixed(val: &ComVariant) {
    assert_eq!(val.vt(), VT_UNKNOWN);
    let expected = reserved_mixed_attribute_value().unwrap();
    // SAFETY: `vt()` was verified to be `VT_UNKNOWN`.
    let got = unsafe { val.as_raw().Anonymous.Anonymous.Anonymous.punkVal };
    assert_eq!(got, expected.as_raw());
}

#[test]
fn long_and_elided_fields_report_spelling_annotation_types_and_visual_lines() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(20)]);

    let long_val = "Hello wrnog world\nnext line";
    let mut long_field = Node::new(Role::MultilineTextInput);
    long_field.set_value(long_val);
    long_field.set_text_selection(TextSelection {
        anchor: WeakPosition { node: NodeId(1), character_index: 6 },
        focus: WeakPosition { node: NodeId(1), character_index: 11 },
    });
    long_field.set_children(vec![NodeId(2)]);

    let mut long_box = Node::new(Role::GenericContainer);
    long_box.set_class_name("\x1frune-lines");
    long_box.set_author_id("1234:0");
    long_box.set_children(vec![NodeId(3), NodeId(4), NodeId(5), NodeId(6)]);

    let mut seg0 = Node::new(Role::GenericContainer);
    seg0.set_class_name("\x1frune-line");
    seg0.set_author_id("0:6");
    seg0.set_next_on_line(NodeId(4));

    let mut seg1 = Node::new(Role::GenericContainer);
    seg1.set_class_name("\x1frune-line");
    seg1.set_author_id("6:11");
    seg1.set_previous_on_line(NodeId(3));
    seg1.set_next_on_line(NodeId(5));
    seg1.set_is_spelling_error();

    let mut seg2 = Node::new(Role::GenericContainer);
    seg2.set_class_name("\x1frune-line");
    seg2.set_author_id("11:18");
    seg2.set_previous_on_line(NodeId(4));

    let mut seg3 = Node::new(Role::GenericContainer);
    seg3.set_class_name("\x1frune-line");
    seg3.set_author_id("18:27");

    let elided_val = "wrnog visible extra filler before anotherr hidden";
    let mut elided_field = Node::new(Role::TextInput);
    elided_field.set_value(elided_val);
    elided_field.set_text_selection(TextSelection {
        anchor: WeakPosition { node: NodeId(20), character_index: 0 },
        focus: WeakPosition { node: NodeId(20), character_index: 0 },
    });
    elided_field.set_children(vec![NodeId(21)]);

    let mut elided_box = Node::new(Role::GenericContainer);
    elided_box.set_class_name("\x1frune-lines");
    elided_box.set_author_id("5678:0");
    elided_box.set_children(vec![NodeId(22), NodeId(23)]);

    let mut eseg0 = Node::new(Role::GenericContainer);
    eseg0.set_class_name("\x1frune-line");
    eseg0.set_author_id("0:5");
    eseg0.set_next_on_line(NodeId(23));
    eseg0.set_is_spelling_error();

    let mut eseg1 = Node::new(Role::GenericContainer);
    eseg1.set_class_name("\x1frune-line");
    eseg1.set_author_id("5:49");
    eseg1.set_previous_on_line(NodeId(22));

    let ctx = make_context(vec![
        (NodeId(0), root),
        (NodeId(1), long_field),
        (NodeId(2), long_box),
        (NodeId(3), seg0),
        (NodeId(4), seg1),
        (NodeId(5), seg2),
        (NodeId(6), seg3),
        (NodeId(20), elided_field),
        (NodeId(21), elided_box),
        (NodeId(22), eseg0),
        (NodeId(23), eseg1),
    ]);

    let weak = Arc::downgrade(&ctx);
    let range = |id, a, b| -> ComPtr<ITextRangeProvider> {
        PlatformRange::new_long(&weak, id, a, b).into_com()
    };

    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        let err_val = test_client::range_get_attribute_value(&range(NodeId(1), 6, 11), UIA_AnnotationTypesAttributeId).unwrap();
        assert_eq!(read_annotation_ids(&err_val), vec![AnnotationType_SpellingError]);

        let clean_val = test_client::range_get_attribute_value(&range(NodeId(1), 0, 6), UIA_AnnotationTypesAttributeId).unwrap();
        assert_eq!(clean_val.vt(), VT_EMPTY);

        let mixed_val = test_client::range_get_attribute_value(&range(NodeId(1), 0, 11), UIA_AnnotationTypesAttributeId).unwrap();
        assert_mixed(&mixed_val);

        let caret_in_err = test_client::range_get_attribute_value(&range(NodeId(1), 8, 8), UIA_AnnotationTypesAttributeId).unwrap();
        assert_eq!(read_annotation_ids(&caret_in_err), vec![AnnotationType_SpellingError]);

        let caret_after_err = test_client::range_get_attribute_value(&range(NodeId(1), 11, 11), UIA_AnnotationTypesAttributeId).unwrap();
        assert_eq!(caret_after_err.vt(), VT_EMPTY);

        let caret_pos = test_client::range_get_attribute_value(&range(NodeId(1), 6, 6), UIA_CaretPositionAttributeId).unwrap();
        assert_eq!(caret_pos.vt(), VT_I4);
        assert_eq!(caret_pos.as_raw().Anonymous.Anonymous.Anonymous.lVal, CaretPosition_Unknown);

        let line_range = range(NodeId(1), 2, 2);
        test_client::range_expand_to_enclosing_unit(&line_range, TextUnit_Line).unwrap();
        assert_eq!(test_client::range_get_text(&line_range, -1).unwrap().to_string_lossy(), "Hello wrnog world\n");

        let e_err = test_client::range_get_attribute_value(&range(NodeId(20), 0, 5), UIA_AnnotationTypesAttributeId).unwrap();
        assert_eq!(read_annotation_ids(&e_err), vec![AnnotationType_SpellingError]);
        let e_hidden = test_client::range_get_attribute_value(&range(NodeId(20), 34, 42), UIA_AnnotationTypesAttributeId).unwrap();
        assert_eq!(e_hidden.vt(), VT_EMPTY);
        let e_mixed = test_client::range_get_attribute_value(&range(NodeId(20), 0, elided_val.len()), UIA_AnnotationTypesAttributeId).unwrap();
        assert_mixed(&e_mixed);
    }
}

#[test]
fn text_runs_report_spelling_annotation_types_and_headings_landmarks_map() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(10), NodeId(11), NodeId(12)]);

    let mut input = Node::new(Role::TextInput);
    input.set_children(vec![NodeId(2), NodeId(3)]);

    let mut run_ok = Node::new(Role::TextRun);
    run_ok.set_value("Hi ");
    run_ok.set_character_lengths(vec![1; 3]);
    run_ok.set_next_on_line(NodeId(3));

    let mut run_err = Node::new(Role::TextRun);
    run_err.set_value("wrnog");
    run_err.set_character_lengths(vec![1; 5]);
    run_err.set_previous_on_line(NodeId(2));
    run_err.set_is_spelling_error();

    let mut h1 = Node::new(Role::Heading);
    h1.set_level(0);
    h1.set_label("Title");

    let mut nav = Node::new(Role::Navigation);
    nav.set_label("Primary");

    let mut region = Node::new(Role::Region);
    region.set_label("Inspector");

    let ctx = make_context(vec![
        (NodeId(0), root),
        (NodeId(1), input),
        (NodeId(2), run_ok),
        (NodeId(3), run_err),
        (NodeId(10), h1),
        (NodeId(11), nav),
        (NodeId(12), region),
    ]);

    let input_el: ComPtr<IRawElementProviderSimple> =
        ctx.get_or_create_platform_node(NodeId(1)).unwrap().into_simple();
    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        let tp: ComPtr<ITextProvider> = test_client::get_pattern_provider(&input_el, UIA_TextPatternId)
            .unwrap()
            .unwrap()
            .cast()
            .unwrap();
        let doc = test_client::document_range(&tp).unwrap();
        let mixed = test_client::range_get_attribute_value(&doc, UIA_AnnotationTypesAttributeId).unwrap();
        assert_mixed(&mixed);

        let h1_el = ctx.get_or_create_platform_node(NodeId(10)).unwrap().into_simple();
        let hl = test_client::get_property_value(&h1_el, UIA_HeadingLevelPropertyId).unwrap();
        assert_eq!(hl.vt(), VT_I4);
        assert_eq!(hl.as_raw().Anonymous.Anonymous.Anonymous.lVal, HeadingLevel1);
        let hap = test_client::get_property_value(&h1_el, UIA_AriaPropertiesPropertyId).unwrap();
        assert_eq!(hap.vt(), VT_BSTR);
        let hbstr = ManuallyDrop::new(BStr::from_raw(hap.as_raw().Anonymous.Anonymous.Anonymous.bstrVal));
        assert_eq!(hbstr.to_string_lossy(), "level=1");

        let nav_el = ctx.get_or_create_platform_node(NodeId(11)).unwrap().into_simple();
        let lm = test_client::get_property_value(&nav_el, UIA_LandmarkTypePropertyId).unwrap();
        assert_eq!(lm.vt(), VT_I4);
        assert_eq!(lm.as_raw().Anonymous.Anonymous.Anonymous.lVal, UIA_NavigationLandmarkTypeId);

        let reg_el = ctx.get_or_create_platform_node(NodeId(12)).unwrap().into_simple();
        let rlm = test_client::get_property_value(&reg_el, UIA_LandmarkTypePropertyId).unwrap();
        assert_eq!(rlm.as_raw().Anonymous.Anonymous.Anonymous.lVal, UIA_CustomLandmarkTypeId);
        let rloc = test_client::get_property_value(&reg_el, UIA_LocalizedLandmarkTypePropertyId).unwrap();
        assert_eq!(rloc.vt(), VT_BSTR);
        let bstr = ManuallyDrop::new(BStr::from_raw(rloc.as_raw().Anonymous.Anonymous.Anonymous.bstrVal));
        assert_eq!(bstr.to_string_lossy(), "region");
    }
}
#[test]
fn bounds_only_skip_detects_grandchild_text_edit_via_change_flags() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);

    let mut field = Node::new(Role::MultilineTextInput);
    field.set_bounds(Rect::new(0.0, 0.0, 200.0, 60.0));
    field.set_children(vec![NodeId(2)]);

    let mut heading = Node::new(Role::Heading);
    heading.set_children(vec![NodeId(3)]);

    let mut run = Node::new(Role::TextRun);
    run.set_value("hello");
    run.set_character_lengths(vec![1; 5]);
    run.set_character_positions(vec![0.0, 8.0, 16.0, 24.0, 32.0]);
    run.set_character_widths(vec![8.0; 5]);

    let mut tree = A11yTree::new(
        TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), field.clone()),
                (NodeId(2), heading),
                (NodeId(3), run.clone()),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        false,
    );

    struct Probe {
        target: NodeId,
        dirty: rune_core::fx::FxHashSet<NodeId>,
        bounds_only: Option<bool>,
    }
    impl BridgeChangeHandler for Probe {
        fn node_added(&mut self, _node: &NodeRef<'_>) {}
        fn node_updated(&mut self, old_node: &NodeRef<'_>, new_node: &NodeRef<'_>, flags: ChangeFlags) {
            if flags != ChangeFlags::BOUNDS_OR_TRANSFORM && new_node.role() == Role::TextRun {
                let mut p = new_node.parent();
                while let Some(anc) = p {
                    self.dirty.insert(anc.id());
                    p = anc.parent();
                }
            }
            if new_node.id() == self.target {
                self.bounds_only = Some(is_bounds_or_transform_only(
                    old_node,
                    new_node,
                    flags,
                    &self.dirty,
                ));
            }
        }
        fn focus_moved(&mut self, _old: Option<&NodeRef<'_>>, _new: Option<&NodeRef<'_>>) {}
        fn node_removed(&mut self, _node: &NodeRef<'_>) {}
    }

    let mut moved_field = field;
    moved_field.set_bounds(Rect::new(0.0, 10.0, 200.0, 70.0));
    let mut edited_run = run;
    edited_run.set_value("world");
    let mut probe = Probe {
        target: NodeId(1),
        dirty: Default::default(),
        bounds_only: None,
    };
    tree.apply_update(
        TreeUpdate {
            nodes: vec![(NodeId(1), moved_field.clone()), (NodeId(3), edited_run)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
        &mut probe,
    );
    assert_eq!(probe.bounds_only, Some(false));

    let mut moved_again = moved_field;
    moved_again.set_bounds(Rect::new(0.0, 20.0, 200.0, 80.0));
    let mut probe2 = Probe {
        target: NodeId(1),
        dirty: Default::default(),
        bounds_only: None,
    };
    tree.apply_update(
        TreeUpdate {
            nodes: vec![(NodeId(1), moved_again)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
        &mut probe2,
    );
    assert_eq!(probe2.bounds_only, Some(true));
}

#[test]
fn item_size_of_set_overrides_container_without_leaking_onto_containers() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(6), NodeId(8), NodeId(10)]);

    let mut tree = Node::new(Role::Tree);
    tree.set_author_id("tree");
    tree.set_size_of_set(2);
    tree.set_children(vec![NodeId(2), NodeId(3)]);

    let mut level1 = Node::new(Role::TreeItem);
    level1.set_author_id("level1");
    level1.set_level(0);
    level1.set_position_in_set(0);
    level1.set_size_of_set(2);

    let mut level2 = Node::new(Role::TreeItem);
    level2.set_author_id("level2");
    level2.set_level(1);
    level2.set_position_in_set(2);
    level2.set_size_of_set(3);

    let mut listbox = Node::new(Role::ListBox);
    listbox.set_author_id("listbox");
    listbox.set_size_of_set(4);
    listbox.set_children(vec![NodeId(7)]);

    let mut option = Node::new(Role::ListBoxOption);
    option.set_author_id("option");
    option.set_position_in_set(1);

    let mut treegrid = Node::new(Role::TreeGrid);
    treegrid.set_author_id("treegrid");
    treegrid.set_size_of_set(2);
    treegrid.set_children(vec![NodeId(9)]);

    let mut row = Node::new(Role::Row);
    row.set_author_id("row");
    row.set_level(1);
    row.set_position_in_set(0);
    row.set_size_of_set(5);

    let mut group = Node::new(Role::Group);
    group.set_author_id("group");
    group.set_size_of_set(3);

    let t = A11yTree::new(
        TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), tree),
                (NodeId(2), level1),
                (NodeId(3), level2),
                (NodeId(6), listbox),
                (NodeId(7), option),
                (NodeId(8), treegrid),
                (NodeId(9), row),
                (NodeId(10), group),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        false,
    );
    let size_of = |id: NodeId| {
        let node = t.node_by_id(id).unwrap();
        let mut buf = Vec::new();
        NodeWrapper { node: &node, string_buffer: &mut buf }.size_of_set()
    };

    assert_eq!(size_of(NodeId(1)), None);
    assert_eq!(size_of(NodeId(2)), Some(2));
    assert_eq!(size_of(NodeId(3)), Some(3));
    assert_eq!(size_of(NodeId(6)), None);
    assert_eq!(size_of(NodeId(7)), Some(4));
    assert_eq!(size_of(NodeId(8)), None);
    assert_eq!(size_of(NodeId(9)), Some(5));
    assert_eq!(size_of(NodeId(10)), None);
}

#[test]
fn string_buffer_pool_reuses_and_caps_allocations() {
    std::thread::spawn(|| {
        let ptr = {
            let mut buf = StringBuffer::acquire();
            buf.extend(std::iter::repeat_n(0u16, 64));
            buf.as_ptr()
        };
        let buf = StringBuffer::acquire();
        assert_eq!(buf.as_ptr(), ptr);
        assert!(buf.capacity() >= 64);
        drop(buf);

        let mut a = StringBuffer::acquire();
        let mut b = StringBuffer::acquire();
        a.push(1);
        b.push(2);
        assert_ne!(a.as_ptr(), b.as_ptr());
        drop((a, b));

        {
            let mut big = StringBuffer::acquire();
            big.reserve(MAX_RETAINED_SCRATCH_CAPACITY * 4);
            assert!(big.capacity() > MAX_RETAINED_SCRATCH_CAPACITY);
        }
        let next = StringBuffer::acquire();
        assert!(next.capacity() <= MAX_RETAINED_SCRATCH_CAPACITY);
        drop(next);

        let bufs: Vec<_> = (0..MAX_POOLED_BUFFERS + 1)
            .map(|_| {
                let mut buf = StringBuffer::acquire();
                buf.reserve(64);
                buf
            })
            .collect();
        drop(bufs);
        let reacquired: Vec<_> = (0..MAX_POOLED_BUFFERS + 1)
            .map(|_| StringBuffer::acquire())
            .collect();
        let reused = reacquired.iter().filter(|buf| buf.capacity() >= 64).count();
        assert_eq!(reused, MAX_POOLED_BUFFERS);
    })
    .join()
    .unwrap();
}
#[repr(C)]
struct ForeignRangeCom {
    vtbl: *const ITextRangeProviderVtbl,
    refs: AtomicU32,
}

// SAFETY: `ForeignRangeCom` is `#[repr(C)]` with its single vtable pointer at slot 0 and refcount 1.
unsafe impl ComServer for ForeignRangeCom {
    fn ref_count(&self) -> &AtomicU32 { &self.refs }
    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        (*iid == ITextRangeProvider::IID).then_some(this.cast())
    }
}

unsafe extern "system" fn f_out_ptr(_: *mut c_void, _: *mut *mut c_void) -> HResult { HResult::E_NOTIMPL }
unsafe extern "system" fn f_cmp(_: *mut c_void, _: *mut c_void, _: *mut BOOL) -> HResult { HResult::E_NOTIMPL }
unsafe extern "system" fn f_cmp_ep(_: *mut c_void, _: TextPatternRangeEndpoint, _: *mut c_void, _: TextPatternRangeEndpoint, _: *mut i32) -> HResult { HResult::E_NOTIMPL }
unsafe extern "system" fn f_unit(_: *mut c_void, _: TextUnit) -> HResult { HResult::E_NOTIMPL }
unsafe extern "system" fn f_find_attr(_: *mut c_void, _: UIA_TEXTATTRIBUTE_ID, _: VARIANT, _: BOOL, _: *mut *mut c_void) -> HResult { HResult::E_NOTIMPL }
unsafe extern "system" fn f_find_text(_: *mut c_void, _: BSTR, _: BOOL, _: BOOL, _: *mut *mut c_void) -> HResult { HResult::E_NOTIMPL }
unsafe extern "system" fn f_attr(_: *mut c_void, _: UIA_TEXTATTRIBUTE_ID, _: *mut VARIANT) -> HResult { HResult::E_NOTIMPL }
unsafe extern "system" fn f_sa(_: *mut c_void, _: *mut *mut SAFEARRAY) -> HResult { HResult::E_NOTIMPL }
unsafe extern "system" fn f_text(_: *mut c_void, _: i32, _: *mut BSTR) -> HResult { HResult::E_NOTIMPL }
unsafe extern "system" fn f_move(_: *mut c_void, _: TextUnit, _: i32, _: *mut i32) -> HResult { HResult::E_NOTIMPL }
unsafe extern "system" fn f_move_ep(_: *mut c_void, _: TextPatternRangeEndpoint, _: TextUnit, _: i32, _: *mut i32) -> HResult { HResult::E_NOTIMPL }
unsafe extern "system" fn f_move_range(_: *mut c_void, _: TextPatternRangeEndpoint, _: *mut c_void, _: TextPatternRangeEndpoint) -> HResult { HResult::E_NOTIMPL }
unsafe extern "system" fn f_void(_: *mut c_void) -> HResult { HResult::E_NOTIMPL }
unsafe extern "system" fn f_scroll(_: *mut c_void, _: BOOL) -> HResult { HResult::E_NOTIMPL }

static FOREIGN_RANGE_VTBL: ITextRangeProviderVtbl = ITextRangeProviderVtbl {
    base: iunknown_vtbl_for_slot::<ForeignRangeCom, 0>(),
    Clone: f_out_ptr,
    Compare: f_cmp,
    CompareEndpoints: f_cmp_ep,
    ExpandToEnclosingUnit: f_unit,
    FindAttribute: f_find_attr,
    FindText: f_find_text,
    GetAttributeValue: f_attr,
    GetBoundingRectangles: f_sa,
    GetEnclosingElement: f_out_ptr,
    GetText: f_text,
    Move: f_move,
    MoveEndpointByUnit: f_move_ep,
    MoveEndpointByRange: f_move_range,
    Select: f_void,
    AddToSelection: f_void,
    RemoveFromSelection: f_void,
    ScrollIntoView: f_scroll,
    GetChildren: f_sa,
};

fn make_foreign_range() -> ComPtr<ITextRangeProvider> {
    let raw = Box::into_raw(Box::new(ForeignRangeCom {
        vtbl: &FOREIGN_RANGE_VTBL,
        refs: AtomicU32::new(1),
    }))
    .cast::<c_void>();
    // SAFETY: `raw` is a fresh `ForeignRangeCom` with refcount 1.
    unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
}

#[test]
fn foreign_range_and_cross_context_long_range_return_invalid_arg_and_safe_array_drops_refs() {
    use super::util::invalid_arg;

    let make_long_ctx = || {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);
        let mut field = Node::new(Role::MultilineTextInput);
        field.set_value("hello world");
        field.set_text_selection(TextSelection {
            anchor: WeakPosition { node: NodeId(1), character_index: 0 },
            focus: WeakPosition { node: NodeId(1), character_index: 5 },
        });
        make_context(vec![(NodeId(0), root), (NodeId(1), field)])
    };

    let ctx_a = make_long_ctx();
    let ctx_b = make_long_ctx();
    let range_a = PlatformRange::new_long(&Arc::downgrade(&ctx_a), NodeId(1), 0, 5).into_com();
    let range_b = PlatformRange::new_long(&Arc::downgrade(&ctx_b), NodeId(1), 0, 5).into_com();
    let foreign = make_foreign_range();

    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        assert_eq!(test_client::range_compare(&range_a, &foreign), Err(invalid_arg()));
        assert_eq!(
            test_client::range_compare_endpoints(&range_a, TextPatternRangeEndpoint_Start, &foreign, TextPatternRangeEndpoint_Start),
            Err(invalid_arg())
        );
        assert_eq!(
            test_client::range_move_endpoint_by_range(&range_a, TextPatternRangeEndpoint_End, &foreign, TextPatternRangeEndpoint_End),
            Err(invalid_arg())
        );
        assert_eq!(
            test_client::range_compare_endpoints(&range_a, TextPatternRangeEndpoint_Start, &range_b, TextPatternRangeEndpoint_Start),
            Err(invalid_arg())
        );
        assert_eq!(
            test_client::range_move_endpoint_by_range(&range_a, TextPatternRangeEndpoint_End, &range_b, TextPatternRangeEndpoint_End),
            Err(invalid_arg())
        );
    }

    // SafeArray RAII drop releases COM refcounts when not transferred via into_raw().
    let com_obj = super::node::PlatformNode::new(&ctx_a, NodeId(1));
    assert!(com_obj.is_reference_count_one());
    {
        let sa = SafeArray::create_vector(VT_UNKNOWN, 1).unwrap();
        let unk: ComPtr<IUnknown> = com_obj.to_simple().cast().unwrap();
        assert!(!com_obj.is_reference_count_one());
        let idx = 0i32;
        // SAFETY: `sa` is valid with 1 slot and `unk.as_raw()` is a live `IUnknown`.
        HResult(unsafe { SafeArrayPutElement(sa.as_raw(), &idx, unk.as_raw()) }).ok().unwrap();
        drop(unk);
        assert!(!com_obj.is_reference_count_one(), "SAFEARRAY must hold its own COM ref");
    }
    assert!(com_obj.is_reference_count_one(), "SafeArray::drop must release COM ref");
}

#[test]
fn platform_range_com_supports_agile_object_and_free_threaded_marshaler() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);
    let mut field = Node::new(Role::MultilineTextInput);
    field.set_value("hello");
    field.set_text_selection(TextSelection {
        anchor: WeakPosition { node: NodeId(1), character_index: 0 },
        focus: WeakPosition { node: NodeId(1), character_index: 0 },
    });
    let ctx = make_context(vec![(NodeId(0), root), (NodeId(1), field)]);
    let range = PlatformRange::new_long(&Arc::downgrade(&ctx), NodeId(1), 0, 5).into_com();
    let canonical_unk: ComPtr<IUnknown> = range.cast().unwrap();
    assert_eq!(canonical_unk.as_raw(), range.as_raw());

    let agile: ComPtr<test_client::IAgileObject> = range.cast().unwrap();
    assert_eq!(agile.as_raw(), canonical_unk.as_raw());
    drop(agile);

    let marshal0: ComPtr<test_client::IMarshal> = range.cast().unwrap();
    let marshal1: ComPtr<test_client::IMarshal> = range.cast().unwrap();
    assert_eq!(marshal0.as_raw(), marshal1.as_raw(), "cached FTM pointer must be reused");
    let marshal_unk: ComPtr<IUnknown> = marshal0.cast().unwrap();
    assert_eq!(marshal_unk.as_raw(), canonical_unk.as_raw());
    drop((marshal_unk, marshal0, marshal1, canonical_unk, range));
}
#[test]
fn uia_culture_property_and_text_attribute_map_bcp47_and_mixed() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2), NodeId(3)]);

    let mut plain = Node::new(Role::Label);
    plain.set_label("Plain");

    let mut en_lbl = Node::new(Role::Label);
    en_lbl.set_label("Hello");
    en_lbl.set_language("en-US");

    let mut mixed_in = Node::new(Role::TextInput);
    mixed_in.set_children(vec![NodeId(10), NodeId(11)]);
    let mut r0 = Node::new(Role::TextRun);
    r0.set_value("Hi ");
    r0.set_language("en-US");
    r0.set_character_lengths(vec![1; 3]);
    r0.set_next_on_line(NodeId(11));
    let mut r1 = Node::new(Role::TextRun);
    r1.set_value("ja");
    r1.set_language("ja-JP");
    r1.set_character_lengths(vec![1; 2]);
    r1.set_previous_on_line(NodeId(10));

    let ctx = make_context(vec![
        (NodeId(0), root),
        (NodeId(1), plain),
        (NodeId(2), en_lbl),
        (NodeId(3), mixed_in),
        (NodeId(10), r0),
        (NodeId(11), r1),
    ]);
    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        let plain_el = ctx.get_or_create_platform_node(NodeId(1)).unwrap().into_simple();
        let plain_v = test_client::get_property_value(&plain_el, UIA_CulturePropertyId).unwrap();
        assert_eq!(plain_v.vt(), VT_EMPTY);

        let en_el = ctx.get_or_create_platform_node(NodeId(2)).unwrap().into_simple();
        let en_v = test_client::get_property_value(&en_el, UIA_CulturePropertyId).unwrap();
        assert_eq!(en_v.vt(), VT_I4);
        assert_eq!(en_v.as_raw().Anonymous.Anonymous.Anonymous.lVal, 0x0409);

        let in_el = ctx.get_or_create_platform_node(NodeId(3)).unwrap().into_simple();
        let tp: ComPtr<ITextProvider> = test_client::get_pattern_provider(&in_el, UIA_TextPatternId)
            .unwrap()
            .unwrap()
            .cast()
            .unwrap();
        let doc = test_client::document_range(&tp).unwrap();
        let mixed_v = test_client::range_get_attribute_value(&doc, UIA_CultureAttributeId).unwrap();
        assert_mixed(&mixed_v);
    }
}

#[test]
fn uia_culture_returns_empty_on_explicit_reset_under_ancestor() {
    let mut root = Node::new(Role::Window);
    root.set_language("fr-FR");
    root.set_children(vec![NodeId(1), NodeId(2), NodeId(3)]);

    let mut inh = Node::new(Role::Label);
    inh.set_label("Bonjour");

    let mut clr = Node::new(Role::Label);
    clr.set_label("Default");
    clr.set_language("");

    let mut clr_in = Node::new(Role::TextInput);
    clr_in.set_language("");
    clr_in.set_children(vec![NodeId(10)]);
    let mut r0 = Node::new(Role::TextRun);
    r0.set_value("ok");
    r0.set_character_lengths(vec![1; 2]);

    let ctx = make_context(vec![
        (NodeId(0), root),
        (NodeId(1), inh),
        (NodeId(2), clr),
        (NodeId(3), clr_in),
        (NodeId(10), r0),
    ]);
    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        let inh_el = ctx.get_or_create_platform_node(NodeId(1)).unwrap().into_simple();
        let inh_v = test_client::get_property_value(&inh_el, UIA_CulturePropertyId).unwrap();
        assert_eq!(inh_v.vt(), VT_I4);
        assert_eq!(inh_v.as_raw().Anonymous.Anonymous.Anonymous.lVal, 0x040C);

        let clr_el = ctx.get_or_create_platform_node(NodeId(2)).unwrap().into_simple();
        let clr_v = test_client::get_property_value(&clr_el, UIA_CulturePropertyId).unwrap();
        assert_eq!(clr_v.vt(), VT_EMPTY);

        let in_el = ctx.get_or_create_platform_node(NodeId(3)).unwrap().into_simple();
        let tp: ComPtr<ITextProvider> = test_client::get_pattern_provider(&in_el, UIA_TextPatternId)
            .unwrap()
            .unwrap()
            .cast()
            .unwrap();
        let doc = test_client::document_range(&tp).unwrap();
        let attr_v = test_client::range_get_attribute_value(&doc, UIA_CultureAttributeId).unwrap();
        assert_eq!(attr_v.vt(), VT_EMPTY);
    }
}

fn full_tree(root: NodeId, focus: NodeId, nodes: Vec<(NodeId, Node)>) -> A11yTree {
    A11yTree::new(
        TreeUpdate { nodes, tree: Some(TreeInfo::new(root)), tree_id: TreeId::ROOT, focus, kind: UpdateKind::Full },
        false,
    )
}

#[test]
fn placeholder_root_preserves_fragment_root_identity_and_never_leaks_placeholder_node_id() {
    use core::sync::atomic::Ordering;
    use super::com::{IRawElementProviderFragment, IRawElementProviderFragmentRoot};

    let tree = full_tree(NodeId(0), NodeId(0), vec![(NodeId(0), Node::new(Role::Window))]);
    let ctx = Context::new(WindowHandle(ptr::null_mut()), tree, Arc::new(DummyActionHandler), true);
    let simple = ctx.get_or_create_placeholder_root().unwrap().to_simple();
    let frag: ComPtr<IRawElementProviderFragment> = simple.cast().unwrap();
    let expected: ComPtr<IRawElementProviderFragmentRoot> = simple.cast().unwrap();
    assert_eq!(ctx.platform_node_count(), 0);
    // SAFETY: in-process COM provider calls and `UiaHostProviderFromHwnd` probe in unit test.
    unsafe {
        let mut raw = ptr::null_mut();
        assert_eq!((frag.vtbl().FragmentRoot)(frag.as_raw(), &mut raw), HResult::S_OK);
        assert_eq!(ComPtr::<IRawElementProviderFragmentRoot>::from_raw(raw).unwrap().as_raw(), expected.as_raw());
        assert_eq!(ctx.platform_node_count(), 0);
        let (mut host, mut direct) = (ptr::null_mut(), ptr::null_mut());
        let host_hr = (simple.vtbl().HostRawElementProvider)(simple.as_raw(), &mut host);
        let direct_hr = HResult(UiaHostProviderFromHwnd(ptr::null_mut(), &mut direct));
        drop((ComPtr::<IUnknown>::from_raw(host), ComPtr::<IUnknown>::from_raw(direct)));
        assert_eq!(host_hr, direct_hr);
        assert!(host_hr.is_err());

        let mut active_root = Node::new(Role::Window);
        active_root.set_children(vec![NodeId(7)]);
        *ctx.write_tree() = full_tree(NodeId(42), NodeId(42), vec![(NodeId(42), active_root), (NodeId(7), Node::new(Role::Label))]);
        ctx.is_placeholder.store(false, Ordering::SeqCst);
        raw = ptr::null_mut();
        assert_eq!((frag.vtbl().FragmentRoot)(frag.as_raw(), &mut raw), HResult::S_OK);
        assert_eq!(ComPtr::<IRawElementProviderFragmentRoot>::from_raw(raw).unwrap().as_raw(), expected.as_raw());
        assert_eq!(ctx.platform_node_count(), 0);
        let child = ctx.get_or_create_platform_node(NodeId(7)).unwrap().into_simple();
        let mut child_host = ptr::dangling_mut::<u8>().cast::<c_void>();
        assert_eq!((child.vtbl().HostRawElementProvider)(child.as_raw(), &mut child_host), HResult::S_OK);
        assert!(child_host.is_null());
    }
}

#[test]
fn queued_events_raise_survives_error_hresults_and_flushes_remaining_batch() {
    use core::sync::atomic::Ordering;
    use super::{adapter::QueuedEvents, util::QueuedEvent};

    const RPC_E_DISCONNECTED: HResult = HResult(0x8001_0108_u32 as i32);
    static FAIL_CALLS: AtomicU32 = AtomicU32::new(0);
    static UNIMPL_CALLS: AtomicU32 = AtomicU32::new(0);
    unsafe extern "system" fn mock_fail(_: *mut c_void, _: NotificationKind, _: NotificationProcessing, _: *mut c_void, _: *mut c_void) -> HResult {
        FAIL_CALLS.fetch_add(1, Ordering::SeqCst); HResult::E_FAIL
    }
    unsafe extern "system" fn mock_unimpl(_: *mut c_void, _: NotificationKind, _: NotificationProcessing, _: *mut c_void, _: *mut c_void) -> HResult {
        UNIMPL_CALLS.fetch_add(1, Ordering::SeqCst); HResult::E_NOTIMPL
    }
    let ctx = make_context(vec![(NodeId(0), Node::new(Role::Window))]);
    let el = ctx.get_or_create_platform_node(NodeId(0)).unwrap().into_simple();
    FAIL_CALLS.store(0, Ordering::SeqCst);
    UNIMPL_CALLS.store(0, Ordering::SeqCst);
    let simple = |event_id| QueuedEvent::Simple { element: el.clone(), event_id };
    let notif = |msg| QueuedEvent::Notification {
        element: el.clone(), kind: NotificationKind_Other, processing: NotificationProcessing_All,
        display_string: BStr::new(msg).unwrap(), activity_id: BStr::new("act").unwrap(),
    };
    let prop = |property_id| QueuedEvent::PropertyChanged {
        element: el.clone(), property_id, old_value: ComVariant::from_i32(0), new_value: ComVariant::from_i32(1),
    };
    let (mut events, mut props, mut fb) = (Vec::new(), Vec::new(), Vec::new());
    QueuedEvents::from_events(vec![
        simple(UIA_AutomationFocusChangedEventId), prop(UIA_NamePropertyId), notif("hi"),
        simple(UIA_LiveRegionChangedEventId), prop(UIA_IsEnabledPropertyId),
    ]).raise_with(
        |_, id| { events.push(id); if events.len() == 1 { RPC_E_DISCONNECTED } else { HResult::S_OK } },
        |_, id, _, _| { props.push(id); if props.len() == 1 { HResult::E_FAIL } else { HResult::S_OK } },
        Some(mock_fail),
        |_, _, _| HResult::S_OK,
    );
    assert_eq!(events, vec![UIA_AutomationFocusChangedEventId, UIA_LiveRegionChangedEventId]);
    assert_eq!(props, vec![UIA_NamePropertyId, UIA_IsEnabledPropertyId]);
    assert_eq!(FAIL_CALLS.load(Ordering::SeqCst), 1);

    QueuedEvents::from_events(vec![notif("fb"), simple(UIA_AutomationFocusChangedEventId)])
        .raise_with(
            |_, id| { fb.push(id); HResult::E_FAIL },
            |_, _, _, _| HResult::S_OK,
            Some(mock_unimpl),
            |_, _, _| HResult::S_OK,
        );
    assert_eq!(UNIMPL_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(fb, vec![UIA_LiveRegionChangedEventId, UIA_AutomationFocusChangedEventId]);
}

#[test]
fn range_get_text_validates_max_length_and_preserves_surrogate_pairs_on_runs_and_long() {
    use super::util::truncate_wide_no_split_surrogate;

    let sample = "a\u{1F600}b"; // UTF-16: ['a', 0xD83D, 0xDE00, 'b']
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2)]);
    let mut long_f = Node::new(Role::MultilineTextInput);
    long_f.set_value(sample);
    let z = WeakPosition { node: NodeId(1), character_index: 0 };
    long_f.set_text_selection(TextSelection { anchor: z, focus: z });
    let mut runs_f = Node::new(Role::TextInput);
    runs_f.set_children(vec![NodeId(10)]);
    let mut run = Node::new(Role::TextRun);
    run.set_value(sample);
    run.set_character_lengths(vec![1, 4, 1]);
    let ctx = make_context(vec![(NodeId(0), root), (NodeId(1), long_f), (NodeId(2), runs_f), (NodeId(10), run)]);
    let long_r = PlatformRange::new_long(&Arc::downgrade(&ctx), NodeId(1), 0, sample.len()).into_com();
    let tp: ComPtr<ITextProvider> = ctx.get_or_create_platform_node(NodeId(2)).unwrap().into_simple().cast().unwrap();
    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        let runs_r = test_client::document_range(&tp).unwrap();
        for r in [&long_r, &runs_r] {
            for bad in [-2, i32::MIN] { assert_eq!(test_client::range_get_text(r, bad).err(), Some(HResult::E_INVALIDARG)); }
            assert_eq!(test_client::range_get_text(r, -1).unwrap().to_string_lossy(), sample);
            assert!(test_client::range_get_text(r, 0).unwrap().is_empty());
            for (n, want) in [(1, "a"), (2, "a"), (3, "a\u{1F600}"), (4, sample), (99, sample)] {
                assert_eq!(test_client::range_get_text(r, n).unwrap().to_string_lossy(), want);
            }
        }
    }
    assert!(truncate_wide_no_split_surrogate(&[0xD83D, 0xDE00], 1).is_empty());
    assert_eq!(truncate_wide_no_split_surrogate(&[0xD83D], 1), &[0xD83D]);
}

#[test]
fn long_range_select_clamps_stale_utf8_offsets_and_caret_window_out_ptrs_zero_on_error() {
    use core::sync::atomic::Ordering;
    use std::sync::Mutex;
    use super::com::{ITextProvider2, IWindowProvider};
    use super::util::{element_not_available, element_not_enabled, not_supported};
    use crate::{Action, ActionData};

    struct Record(Arc<Mutex<Vec<ActionRequest>>>);
    impl ActionHandlerNoMut for Record { fn do_action(&self, r: ActionRequest) { self.0.lock().unwrap().push(r); } }
    let mk_long = |id: NodeId, val: &str, dis: bool| {
        let mut f = Node::new(Role::MultilineTextInput);
        if dis { f.set_disabled(); }
        f.set_value(val);
        let z = WeakPosition { node: id, character_index: 0 };
        f.set_text_selection(TextSelection { anchor: z, focus: z });
        f
    };
    let mk_run = |child: NodeId, dis: bool| {
        let mut f = Node::new(Role::TextInput);
        if dis { f.set_disabled(); }
        f.set_children(vec![child]);
        let mut r = Node::new(Role::TextRun);
        r.set_value("hi"); r.set_character_lengths(vec![1, 1]);
        (f, r)
    };
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5)]);
    let ((runs_dis, r_dis), (runs_ok, r_ok)) = (mk_run(NodeId(30), true), mk_run(NodeId(50), false));
    let log = Arc::new(Mutex::new(Vec::new()));
    let tree = full_tree(NodeId(0), NodeId(1), vec![
        (NodeId(0), root), (NodeId(1), mk_long(NodeId(1), "a\u{00E9}", false)),
        (NodeId(2), mk_long(NodeId(2), "hi", true)), (NodeId(3), runs_dis), (NodeId(30), r_dis),
        (NodeId(4), Node::new(Role::Label)), (NodeId(5), runs_ok), (NodeId(50), r_ok),
    ]);
    let ctx = Context::new(WindowHandle(ptr::null_mut()), tree, Arc::new(Record(Arc::clone(&log))), false);
    let weak = Arc::downgrade(&ctx);
    let doc_of = |id| -> ComPtr<ITextRangeProvider> {
        let tp: ComPtr<ITextProvider> = ctx.get_or_create_platform_node(id).unwrap().into_simple().cast().unwrap();
        // SAFETY: `tp` is a live in-process `ITextProvider` backed by `ctx`.
        unsafe { test_client::document_range(&tp).unwrap() }
    };
    let (stale, inv) = (PlatformRange::new_long(&weak, NodeId(1), 2, 99).into_com(), PlatformRange::new_long(&weak, NodeId(1), 99, 2).into_com());
    let (non_long, dis_long) = (PlatformRange::new_long(&weak, NodeId(4), 0, 1).into_com(), PlatformRange::new_long(&weak, NodeId(2), 0, 1).into_com());
    let (dis_runs, ok_runs) = (doc_of(NodeId(3)), doc_of(NodeId(5)));
    let lbl = ctx.get_or_create_platform_node(NodeId(4)).unwrap().into_simple();
    let (tp2, win): (ComPtr<ITextProvider2>, ComPtr<IWindowProvider>) = (lbl.cast().unwrap(), lbl.cast().unwrap());
    let sel = |a, b| Some(ActionData::SetTextSelection(TextSelection {
        anchor: WeakPosition { node: NodeId(1), character_index: a },
        focus: WeakPosition { node: NodeId(1), character_index: b },
    }));
    // SAFETY: in-process COM provider calls exercising selection guards and `[out]` pointer zeroing.
    unsafe {
        assert_eq!((stale.vtbl().Select)(stale.as_raw()), HResult::S_OK);
        let req = log.lock().unwrap().pop().unwrap();
        assert_eq!((req.action, req.data), (Action::SetTextSelection, sel(1, 3)));
        assert_eq!((inv.vtbl().Select)(inv.as_raw()), HResult::S_OK);
        assert_eq!(log.lock().unwrap().pop().unwrap().data, sel(3, 3));
        assert_eq!((non_long.vtbl().Select)(non_long.as_raw()), element_not_available());
        assert_eq!((dis_long.vtbl().Select)(dis_long.as_raw()), element_not_enabled());
        assert_eq!((dis_runs.vtbl().Select)(dis_runs.as_raw()), element_not_enabled());
        ctx.is_placeholder.store(true, Ordering::SeqCst);
        assert_eq!((stale.vtbl().Select)(stale.as_raw()), element_not_enabled());
        assert_eq!((ok_runs.vtbl().Select)(ok_runs.as_raw()), element_not_enabled());
        assert!(log.lock().unwrap().is_empty());
        ctx.is_placeholder.store(false, Ordering::SeqCst);

        let sentinel = ptr::dangling_mut::<u8>().cast::<c_void>();
        let (mut active, mut out): (BOOL, *mut c_void) = (7, sentinel);
        assert!((tp2.vtbl().GetCaretRange)(tp2.as_raw(), &mut active, &mut out).is_err());
        assert_eq!((active, out.is_null()), (0, true));
        out = sentinel;
        let hr = (tp2.vtbl().GetCaretRange)(tp2.as_raw(), ptr::null_mut(), &mut out);
        assert_eq!((hr, out.is_null()), (HResult::E_POINTER, true));
        active = 7;
        let hr = (tp2.vtbl().GetCaretRange)(tp2.as_raw(), &mut active, ptr::null_mut());
        assert_eq!((hr, active), (HResult::E_POINTER, 0));
        (active, out) = (7, sentinel);
        let hr = (tp2.vtbl().GetCaretRange)(ptr::null_mut(), &mut active, &mut out);
        assert_eq!((hr, active, out.is_null()), (HResult::E_POINTER, 0, true));

        let fns: [unsafe extern "system" fn(*mut c_void, *mut i32) -> HResult; 4] =
            [win.vtbl().CanMaximize, win.vtbl().CanMinimize, win.vtbl().WindowVisualState, win.vtbl().IsTopmost];
        for f in fns {
            let mut v = 77i32;
            let hr = f(win.as_raw(), &mut v); assert_eq!((hr, v), (not_supported(), 0));
            v = 77;
            let hr = f(ptr::null_mut(), &mut v); assert_eq!((hr, v), (HResult::E_POINTER, 0));
            assert_eq!(f(win.as_raw(), ptr::null_mut()), HResult::E_POINTER);
        }
        let mut idle: BOOL = 77;
        let hr = (win.vtbl().WaitForInputIdle)(win.as_raw(), 10, &mut idle); assert_eq!((hr, idle), (not_supported(), 0));
        idle = 77;
        let hr = (win.vtbl().WaitForInputIdle)(ptr::null_mut(), 10, &mut idle); assert_eq!((hr, idle), (HResult::E_POINTER, 0));
        assert_eq!((win.vtbl().WaitForInputIdle)(win.as_raw(), 10, ptr::null_mut()), HResult::E_POINTER);
    }
}
