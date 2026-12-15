//! A retry or fallback pass must drop everything the abandoned pass staged, or rows it culled
//! and windows it picked leak into the tree the retry builds.

use super::*;
use crate::tok::TextStyle;

#[derive(Default)]
struct Form {
    edit: crate::TextEdit,
}

fn view(s: &Form, _: &mut crate::Cx<Form>) -> crate::El {
    crate::col().key("root").size(80.0, 60.0)
        .child(crate::text_input(&s.edit, TextStyle::new(14.0, 400.0)).key("field"))
}

/// A one-item windowed set, so a pass can stage item windows that a retry must drop.
struct Items;

impl crate::VirtualItems for Items {
    fn version(&self) -> u64 { 1 }
    fn keys(&self) -> Vec<String> { vec!["a".to_owned()] }
    fn build(&self, key: &str) -> crate::El { crate::el().key(key).size(8.0, 8.0) }
}

/// A culled row's field that cannot take focus must not enter the committed offscreen inputs
/// as a request: `sync_requested_focus` reads that map past the visible `!focus.disabled` gate.
#[test]
fn a_culled_row_collects_a_disabled_or_opted_out_field_unfocused() {
    let mut edit = crate::TextEdit::new("draft");
    edit.focused = true;
    let form = Form { edit };
    let disabled = crate::text_input(&form.edit, TextStyle::new(14.0, 400.0))
        .key("off")
        .disabled(true)
        .on_edit(|s: &mut Form| &mut s.edit);
    let opted_out = crate::text_input(&form.edit, TextStyle::new(14.0, 400.0))
        .key("skip")
        .focusable(false)
        .on_edit(|s: &mut Form| &mut s.edit);
    for (el, why) in [(disabled, "a disabled field"), (opted_out, "an opted-out field")] {
        let mut inputs = HashMap::default();
        collect_virtual_inputs(&el, "row", 0, false, false, &mut inputs);
        let collected: Vec<_> = inputs.values().collect();
        assert_eq!(collected.len(), 1, "{why} in a culled row is still collected for its edit access");
        assert!(!collected[0].edit.focused, "{why} in a culled row was collected as a focus request");
    }
}

#[test]
fn abandon_build_staging_clears_kept_lists_culled_rows_inputs_and_windows() {
    let mut rt = crate::Runtime::new(Form::default(), view, (80.0, 60.0), Env::default());
    rt.frame(0.0);
    let (core, app) = rt.split_mut();
    let input = core.tree.nodes.iter_mut().find_map(|n| n.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()).and_then(|r| r.input.take())).expect("the view has a field");
    let (mut m, _text) = core.measurement(&app, true);
    m.kept_lists.push(("list".to_owned(), Vec::new()));
    m.virtual_culled.insert("list/row".to_owned());
    m.virtual_inputs.insert("list/row/field".to_owned(), input);
    m.windowed.insert("list".to_owned(), Window {
        same: false,
        renamed: Vec::new(),
        pad_start: 0.0,
        pad_end: 0.0,
        horizontal: false,
        grid_columns: None,
    });

    // Stage one item window, then abandon the pass the way a retry does. Committing after it
    // mounts nothing: the staged keys went with the abandoned pass.
    let mut key_diagnostics = crate::input::key_diagnostics::KeyDiagnostics::non_strict();
    let mut culled = HashSet::default();
    let staged = m.virtual_items.populate_rebuild("items", std::rc::Rc::new(Items), false, None, &mut key_diagnostics, &mut culled);
    assert_eq!(staged.len(), 1, "the staged window builds its item");
    m.abandon_build_staging();
    m.virtual_items.commit_staged();

    assert!(m.kept_lists.is_empty(), "kept lists leaked into the retry");
    assert!(m.virtual_culled.is_empty(), "culled row paths leaked into the retry");
    assert!(m.virtual_inputs.is_empty(), "offscreen focused fields leaked into the retry");
    assert!(m.windowed.is_empty(), "picked windows leaked into the retry");
    assert!(m.virtual_items.mounted_keys("items").next().is_none(), "staged item windows leaked into the retry");
}

#[test]
fn measurement_shares_layout_seen_without_cloning_map_and_light_reuses_empty() {
    struct BoxState;

    fn box_view(_s: &BoxState, cx: &mut crate::Cx<BoxState>) -> crate::El {
        let _seen = cx.layout("panel");
        crate::col().key("root").size(200.0, 120.0).child(crate::el().key("panel").size(80.0, 40.0))
    }

    let mut rt = crate::Runtime::new(BoxState, box_view, (200.0, 120.0), Env::default());
    rt.frame(0.0);

    let (core, app) = rt.split_mut();
    let expected_rect = layout_read::seen_rect(&core.commit.layout_seen.rects, "panel");
    assert_eq!(expected_rect, Some([0.0, 0.0, 80.0, 40.0]));
    let committed_map_ptr: *const HashMap<String, Option<[f32; 4]>> = &*core.commit.layout_seen.rects;

    {
        let (m, _text) = core.measurement(&app, true);
        let m_map_ptr: *const HashMap<String, Option<[f32; 4]>> = &*m.layout_seen;
        assert!(
            std::ptr::eq(m_map_ptr, committed_map_ptr),
            "Full Measurement must share layout_seen Rc<HashMap> without cloning map entries",
        );
        assert_eq!(layout_read::seen_rect(&m.layout_seen, "panel"), expected_rect);
        let cx = m.fresh_cx();
        let cx_map_ptr: *const HashMap<String, Option<[f32; 4]>> = &*cx.layout;
        assert!(std::ptr::eq(cx_map_ptr, committed_map_ptr), "fresh_cx must share layout_seen Rc<HashMap>");
    }

    let light_ptr_a = {
        let (m, _text) = core.build_measurement(MeasureMode::Light {
            app: &app,
            content_sizing: crate::ContentSizing::Fixed,
            content_limits: (None, None),
        });
        assert!(m.layout_seen.is_empty());
        let ptr: *const HashMap<String, Option<[f32; 4]>> = &*m.layout_seen;
        ptr
    };
    let light_ptr_b = {
        let (m, _text) = core.build_measurement(MeasureMode::Light {
            app: &app,
            content_sizing: crate::ContentSizing::Fixed,
            content_limits: (None, None),
        });
        assert!(m.layout_seen.is_empty());
        let ptr: *const HashMap<String, Option<[f32; 4]>> = &*m.layout_seen;
        ptr
    };
    assert!(
        std::ptr::eq(light_ptr_a, light_ptr_b),
        "MeasureMode::Light must reuse a shared empty LayoutRects with zero per-call heap allocations",
    );
}
