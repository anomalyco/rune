//! Unit tests for UIA `ITextRangeProvider` spelling annotations (both `TextRun` and shared
//! `crate::long_text`), visual line expansion, and UIA headings / landmarks.

use std::sync::Arc;

use windows::{
    Win32::{
        Foundation::HWND,
        System::{
            Ole::{SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound},
            Variant::{VARIANT, VT_ARRAY, VT_BSTR, VT_EMPTY, VT_I4, VT_UNKNOWN},
        },
        UI::Accessibility::*,
    },
    core::Interface,
};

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
        WindowHandle(HWND::default()),
        tree,
        Arc::new(DummyActionHandler),
        false,
    )
}

fn read_annotation_ids(val: &VARIANT) -> Vec<i32> {
    assert_eq!(val.vt(), VT_ARRAY | VT_I4);
    // SAFETY: `vt()` was verified to be `VT_ARRAY | VT_I4`.
    let sa = unsafe { val.Anonymous.Anonymous.Anonymous.parray };
    assert!(!sa.is_null());
    // SAFETY: `sa` is a 1D `VT_I4` SAFEARRAY owned by `val`.
    let lb = unsafe { SafeArrayGetLBound(sa, 1) }.unwrap();
    // SAFETY: `sa` is a 1D `VT_I4` SAFEARRAY owned by `val`.
    let ub = unsafe { SafeArrayGetUBound(sa, 1) }.unwrap();
    let mut out = Vec::new();
    for i in lb..=ub {
        let mut item = 0i32;
        // SAFETY: `i` is in `[lb, ub]` and `item` matches `VT_I4`.
        unsafe { SafeArrayGetElement(sa, &i, std::ptr::from_mut(&mut item).cast()) }.unwrap();
        out.push(item);
    }
    out
}

fn assert_mixed(val: &VARIANT) {
    assert_eq!(val.vt(), VT_UNKNOWN);
    // SAFETY: returns UIA's global mixed-attribute sentinel `IUnknown`.
    let expected = unsafe { UiaGetReservedMixedAttributeValue() }.unwrap();
    // SAFETY: `vt()` was verified to be `VT_UNKNOWN`.
    let got = unsafe { (*val.Anonymous.Anonymous.Anonymous.punkVal).as_ref().unwrap() };
    assert_eq!(got, &expected);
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
    let range = |id, a, b| -> ITextRangeProvider { PlatformRange::new_long(&weak, id, a, b).into() };

    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        let err_val = range(NodeId(1), 6, 11)
            .GetAttributeValue(UIA_AnnotationTypesAttributeId)
            .unwrap();
        assert_eq!(read_annotation_ids(&err_val), vec![AnnotationType_SpellingError.0]);

        let clean_val = range(NodeId(1), 0, 6)
            .GetAttributeValue(UIA_AnnotationTypesAttributeId)
            .unwrap();
        assert_eq!(clean_val.vt(), VT_EMPTY);

        let mixed_val = range(NodeId(1), 0, 11)
            .GetAttributeValue(UIA_AnnotationTypesAttributeId)
            .unwrap();
        assert_mixed(&mixed_val);

        let caret_in_err = range(NodeId(1), 8, 8)
            .GetAttributeValue(UIA_AnnotationTypesAttributeId)
            .unwrap();
        assert_eq!(read_annotation_ids(&caret_in_err), vec![AnnotationType_SpellingError.0]);

        let caret_after_err = range(NodeId(1), 11, 11)
            .GetAttributeValue(UIA_AnnotationTypesAttributeId)
            .unwrap();
        assert_eq!(caret_after_err.vt(), VT_EMPTY);

        let caret_pos = range(NodeId(1), 6, 6)
            .GetAttributeValue(UIA_CaretPositionAttributeId)
            .unwrap();
        assert_eq!(caret_pos.vt(), VT_I4);
        assert_eq!(caret_pos.Anonymous.Anonymous.Anonymous.lVal, CaretPosition_Unknown.0);

        let line_range = range(NodeId(1), 2, 2);
        line_range.ExpandToEnclosingUnit(TextUnit_Line).unwrap();
        assert_eq!(line_range.GetText(-1).unwrap().to_string(), "Hello wrnog world\n");

        let e_err = range(NodeId(20), 0, 5)
            .GetAttributeValue(UIA_AnnotationTypesAttributeId)
            .unwrap();
        assert_eq!(read_annotation_ids(&e_err), vec![AnnotationType_SpellingError.0]);
        let e_hidden = range(NodeId(20), 34, 42)
            .GetAttributeValue(UIA_AnnotationTypesAttributeId)
            .unwrap();
        assert_eq!(e_hidden.vt(), VT_EMPTY);
        let e_mixed = range(NodeId(20), 0, elided_val.len())
            .GetAttributeValue(UIA_AnnotationTypesAttributeId)
            .unwrap();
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

    let input_el: IRawElementProviderSimple =
        ctx.get_or_create_platform_node(NodeId(1)).unwrap().into_interface();
    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        let tp: ITextProvider = input_el
            .GetPatternProvider(UIA_TextPatternId)
            .unwrap()
            .cast()
            .unwrap();
        let doc = tp.DocumentRange().unwrap();
        let mixed = doc.GetAttributeValue(UIA_AnnotationTypesAttributeId).unwrap();
        assert_mixed(&mixed);

        let h1_el: IRawElementProviderSimple =
            ctx.get_or_create_platform_node(NodeId(10)).unwrap().into_interface();
        let hl = h1_el.GetPropertyValue(UIA_HeadingLevelPropertyId).unwrap();
        assert_eq!(hl.vt(), VT_I4);
        assert_eq!(hl.Anonymous.Anonymous.Anonymous.lVal, HeadingLevel1.0);

        let nav_el: IRawElementProviderSimple =
            ctx.get_or_create_platform_node(NodeId(11)).unwrap().into_interface();
        let lm = nav_el.GetPropertyValue(UIA_LandmarkTypePropertyId).unwrap();
        assert_eq!(lm.vt(), VT_I4);
        assert_eq!(lm.Anonymous.Anonymous.Anonymous.lVal, UIA_NavigationLandmarkTypeId.0);

        let reg_el: IRawElementProviderSimple =
            ctx.get_or_create_platform_node(NodeId(12)).unwrap().into_interface();
        let rlm = reg_el.GetPropertyValue(UIA_LandmarkTypePropertyId).unwrap();
        assert_eq!(rlm.Anonymous.Anonymous.Anonymous.lVal, UIA_CustomLandmarkTypeId.0);
        let rloc = reg_el.GetPropertyValue(UIA_LocalizedLandmarkTypePropertyId).unwrap();
        assert_eq!(rloc.vt(), VT_BSTR);
        assert_eq!((*rloc.Anonymous.Anonymous.Anonymous.bstrVal).to_string(), "region");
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
#[windows::core::implement(ITextRangeProvider)]
struct ForeignRange;

#[allow(non_snake_case)]
impl ITextRangeProvider_Impl for ForeignRange_Impl {
    fn Clone(&self) -> windows::core::Result<ITextRangeProvider> { Err(windows::Win32::Foundation::E_NOTIMPL.into()) }
    fn Compare(&self, _: windows::core::Ref<ITextRangeProvider>) -> windows::core::Result<windows::core::BOOL> { Err(windows::Win32::Foundation::E_NOTIMPL.into()) }
    fn CompareEndpoints(&self, _: TextPatternRangeEndpoint, _: windows::core::Ref<ITextRangeProvider>, _: TextPatternRangeEndpoint) -> windows::core::Result<i32> { Err(windows::Win32::Foundation::E_NOTIMPL.into()) }
    fn ExpandToEnclosingUnit(&self, _: TextUnit) -> windows::core::Result<()> { Err(windows::Win32::Foundation::E_NOTIMPL.into()) }
    fn FindAttribute(&self, _: UIA_TEXTATTRIBUTE_ID, _: &VARIANT, _: windows::core::BOOL) -> windows::core::Result<ITextRangeProvider> { Err(windows::Win32::Foundation::E_NOTIMPL.into()) }
    fn FindText(&self, _: &windows::core::BSTR, _: windows::core::BOOL, _: windows::core::BOOL) -> windows::core::Result<ITextRangeProvider> { Err(windows::Win32::Foundation::E_NOTIMPL.into()) }
    fn GetAttributeValue(&self, _: UIA_TEXTATTRIBUTE_ID) -> windows::core::Result<VARIANT> { Err(windows::Win32::Foundation::E_NOTIMPL.into()) }
    fn GetBoundingRectangles(&self) -> windows::core::Result<*mut windows::Win32::System::Com::SAFEARRAY> { Err(windows::Win32::Foundation::E_NOTIMPL.into()) }
    fn GetEnclosingElement(&self) -> windows::core::Result<IRawElementProviderSimple> { Err(windows::Win32::Foundation::E_NOTIMPL.into()) }
    fn GetText(&self, _: i32) -> windows::core::Result<windows::core::BSTR> { Err(windows::Win32::Foundation::E_NOTIMPL.into()) }
    fn Move(&self, _: TextUnit, _: i32) -> windows::core::Result<i32> { Err(windows::Win32::Foundation::E_NOTIMPL.into()) }
    fn MoveEndpointByUnit(&self, _: TextPatternRangeEndpoint, _: TextUnit, _: i32) -> windows::core::Result<i32> { Err(windows::Win32::Foundation::E_NOTIMPL.into()) }
    fn MoveEndpointByRange(&self, _: TextPatternRangeEndpoint, _: windows::core::Ref<ITextRangeProvider>, _: TextPatternRangeEndpoint) -> windows::core::Result<()> { Err(windows::Win32::Foundation::E_NOTIMPL.into()) }
    fn Select(&self) -> windows::core::Result<()> { Err(windows::Win32::Foundation::E_NOTIMPL.into()) }
    fn AddToSelection(&self) -> windows::core::Result<()> { Err(windows::Win32::Foundation::E_NOTIMPL.into()) }
    fn RemoveFromSelection(&self) -> windows::core::Result<()> { Err(windows::Win32::Foundation::E_NOTIMPL.into()) }
    fn ScrollIntoView(&self, _: windows::core::BOOL) -> windows::core::Result<()> { Err(windows::Win32::Foundation::E_NOTIMPL.into()) }
    fn GetChildren(&self) -> windows::core::Result<*mut windows::Win32::System::Com::SAFEARRAY> { Err(windows::Win32::Foundation::E_NOTIMPL.into()) }
}

#[test]
fn foreign_range_and_cross_context_long_range_return_invalid_arg_and_safe_array_drops_refs() {
    use windows::Win32::System::Ole::SafeArrayPutElement;
    use windows::Win32::System::Variant::VT_UNKNOWN;
    use windows::core::{IUnknown, IUnknownImpl};
    use super::util::{OwnedSafeArray, invalid_arg};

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
    let range_a: ITextRangeProvider = PlatformRange::new_long(&Arc::downgrade(&ctx_a), NodeId(1), 0, 5).into();
    let range_b: ITextRangeProvider = PlatformRange::new_long(&Arc::downgrade(&ctx_b), NodeId(1), 0, 5).into();
    let foreign: ITextRangeProvider = ForeignRange.into();

    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        assert_eq!(range_a.Compare(&foreign), Err(invalid_arg()));
        assert_eq!(
            range_a.CompareEndpoints(TextPatternRangeEndpoint_Start, &foreign, TextPatternRangeEndpoint_Start),
            Err(invalid_arg())
        );
        assert_eq!(
            range_a.MoveEndpointByRange(TextPatternRangeEndpoint_End, &foreign, TextPatternRangeEndpoint_End),
            Err(invalid_arg())
        );
        assert_eq!(
            range_a.CompareEndpoints(TextPatternRangeEndpoint_Start, &range_b, TextPatternRangeEndpoint_Start),
            Err(invalid_arg())
        );
        assert_eq!(
            range_a.MoveEndpointByRange(TextPatternRangeEndpoint_End, &range_b, TextPatternRangeEndpoint_End),
            Err(invalid_arg())
        );
    }

    // OwnedSafeArray RAII drop releases COM refcounts when not transferred via into_raw().
    let com_obj = super::node::PlatformNode::new(&ctx_a, NodeId(1));
    assert!(com_obj.is_reference_count_one());
    {
        let sa = OwnedSafeArray::create_vector(VT_UNKNOWN, 1).unwrap();
        let unk: IUnknown = com_obj.to_interface::<IRawElementProviderSimple>().cast().unwrap();
        assert!(!com_obj.is_reference_count_one());
        let idx = 0i32;
        // SAFETY: `sa` is valid with 1 slot and `unk.as_raw()` is a live `IUnknown`.
        unsafe { SafeArrayPutElement(sa.as_ptr(), &idx, unk.as_raw()) }.unwrap();
        drop(unk);
        assert!(!com_obj.is_reference_count_one(), "SAFEARRAY must hold its own COM ref");
    }
    assert!(com_obj.is_reference_count_one(), "OwnedSafeArray::drop must release COM ref");
}
