use std::rc::Rc;
use parley::Alignment;
use crate::{TextInput, TextStyle, TextSystem};

#[test]
fn evicting_definite_layout_repoints_shapes_to_surviving_repeat_probe() {
    let style = TextStyle::new(14.0, 400.0);
    let sample = "Definite layout evicted while repeat MaxContent probe survives must still re-break without shaping from scratch.";
    for shape_key in [None, Some(0)] {
        let mut text = TextSystem::default();
        let spec = TextInput { shape_key, ..TextInput::plain(sample, &[], style) };
        drop(text.layout_for_spec(&spec, 1.0, Some(240.0), Alignment::Start));
        text.end_commit();
        #[cfg(not(target_arch = "wasm32"))]
        for _ in 0..super::evict::TRIM_MAX_AGE_COMMITS {
            text.end_commit();
        }
        let probe = text.layout_for_spec(&spec, 1.0, None, Alignment::Start);
        assert_eq!((probe.len(), text.shaped, text.cached_layout_count()), (1, 1, 2));
        drop(probe);
        text.end_commit();
        text.rest();
        assert_eq!((text.cached_layout_count(), text.shapes.len()), (1, 1));
        if let Some(sk) = shape_key { assert!(text.shapes.contains_key(&sk)); }
        assert!(text.shapes.values().all(|k| text.layouts.contains_key(k)));
        let rebroken_before = text.rebroken;
        let def_b = text.layout_for_spec(&spec, 1.0, Some(180.0), Alignment::Start);
        let ptr_b = Rc::as_ptr(&def_b);
        assert!(def_b.len() > 1);
        assert_eq!((text.shaped, text.rebroken), (1, rebroken_before + 1));
        drop(def_b);
        text.end_commit();
        let def_c = text.layout_for_spec(&spec, 1.0, Some(140.0), Alignment::Start);
        assert_eq!((Rc::as_ptr(&def_c), text.shaped), (ptr_b, 1));
    }
}
