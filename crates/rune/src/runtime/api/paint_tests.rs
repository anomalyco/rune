use std::cell::Cell;
use std::rc::Rc;

use super::*;
use crate::compose::{Compositor, Frame};

#[derive(Default)]
struct ComposerState {
    instance_count: usize,
    mark_hits: usize,
    surface_count: usize,
    atlas_pages: usize,
    images_paused: bool,
}

fn sample_view(_: &ComposerState, _: &mut Cx<ComposerState>) -> El {
    crate::el::col()
        .child(crate::el::el().mark(7).fill(Color::WHITE).w(40.0).h(20.0))
        .child(crate::el::el().mark(9).fill(Color::WHITE).w(20.0).h(10.0))
        .child(crate::el::text("hello").mark(9))
}

fn empty_view<S: 'static>(_: &S, _: &mut Cx<S>) -> El {
    crate::el::el().fill(Color::WHITE).w(24.0).h(16.0)
}

fn observe_and_touch(
    state: &mut ComposerState,
    instances: &[Instance],
    marks: &[u32],
    #[cfg(feature = "media")]
    surfaces: &[crate::native_surface::SurfaceDraw],
    atlas: &mut crate::text::Atlas,
    images: &mut crate::pixels::ImageAtlas,
) {
    state.instance_count = instances.len();
    state.mark_hits = marks.iter().filter(|&&m| m == 7 || m == 9).count();
    #[cfg(feature = "media")]
    { state.surface_count = surfaces.len(); }
    atlas.invalidate();
    state.atlas_pages = atlas.page_count();
    images.set_animated_images_paused(true);
    state.images_paused = images.animated_images_paused();
}

#[test]
fn paint_buffers_mut_exposes_disjoint_render_buffers() {
    let mut rt = Runtime::new(
        ComposerState::default(),
        sample_view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.track_marks = true;
    rt.frame(0.0);

    let (inst_ptr, inst_len, marks_ptr, marks_len) = {
        let paint = rt.paint_buffers_mut();
        assert!(!paint.instances.is_empty());
        assert_eq!(paint.marks.len(), paint.instances.len());
        assert!(paint.marks.contains(&7));
        #[cfg(feature = "media")]
        assert!(paint.surfaces.is_empty());
        paint.atlas.invalidate();
        assert!(paint.atlas.page_count() >= 1);
        paint.images.set_animated_images_paused(true);
        assert!(paint.images.animated_images_paused());
        (
            paint.instances.as_ptr(),
            paint.instances.len(),
            paint.marks.as_ptr(),
            paint.marks.len(),
        )
    };

    assert_eq!(inst_ptr, rt.instances.as_ptr());
    assert_eq!(inst_len, rt.instances.len());
    assert_eq!(marks_ptr, rt.marks.as_ptr());
    assert_eq!(marks_len, rt.marks.len());
    #[cfg(feature = "media")]
    {
        let (surfaces_ptr, surfaces_len) = {
            let paint = rt.paint_buffers_mut();
            (paint.surfaces.as_ptr(), paint.surfaces.len())
        };
        assert_eq!(surfaces_ptr, rt.surfaces.as_ptr());
        assert_eq!(surfaces_len, rt.surfaces.len());
    }
    assert!(rt.images.animated_images_paused());
}

#[test]
fn split_state_and_paint_mut_allows_simultaneous_state_and_buffer_borrows() {
    let mut rt = Runtime::new(
        ComposerState::default(),
        sample_view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.track_marks = true;
    rt.frame(0.0);

    {
        let (state, paint) = rt.split_state_and_paint_mut();
        observe_and_touch(
            state,
            paint.instances,
            paint.marks,
            #[cfg(feature = "media")]
            paint.surfaces,
            paint.atlas,
            paint.images,
        );
    }

    assert_eq!(rt.state.instance_count, rt.instances.len());
    assert!(rt.state.mark_hits >= 2);
    assert_eq!(rt.state.surface_count, rt.surfaces.len());
    assert!(rt.state.atlas_pages >= 1);
    assert!(rt.state.images_paused);
    assert!(rt.images.animated_images_paused());
}

#[test]
fn split_state_and_paint_mut_preserves_state_layout_invariants() {
    #[repr(align(64))]
    struct OverAligned(u32);

    struct DropCounter(Rc<Cell<usize>>);

    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    let mut zst = Runtime::new((), empty_view, (80.0, 60.0), Env::new(true, 1.0));
    zst.frame(0.0);
    {
        let (state, paint) = zst.split_state_and_paint_mut();
        let () = *state;
        assert!(!paint.instances.is_empty());
        paint.atlas.invalidate();
        paint.images.set_animated_images_paused(true);
    }
    assert!(zst.images.animated_images_paused());

    let mut aligned = Runtime::new(
        OverAligned(5),
        empty_view,
        (80.0, 60.0),
        Env::new(true, 1.0),
    );
    aligned.frame(0.0);
    {
        let (state, paint) = aligned.split_state_and_paint_mut();
        state.0 = paint.instances.len() as u32 + 10;
        paint.atlas.invalidate();
        paint.images.set_animated_images_paused(true);
    }
    assert_eq!(aligned.state.0, aligned.instances.len() as u32 + 10);

    let drops = Rc::new(Cell::new(0));
    {
        let mut counted = Runtime::new(
            DropCounter(Rc::clone(&drops)),
            empty_view,
            (80.0, 60.0),
            Env::new(true, 1.0),
        );
        counted.frame(0.0);
        let (state, paint) = counted.split_state_and_paint_mut();
        assert_eq!(state.0.get(), 0);
        assert!(!paint.instances.is_empty());
        paint.atlas.invalidate();
    }
    assert_eq!(drops.get(), 1, "state with Drop must drop exactly once");
}

#[test]
fn runtime_core_paint_buffers_mut_matches_runtime() {
    let mut rt = Runtime::new(
        ComposerState::default(),
        sample_view,
        (160.0, 90.0),
        Env::new(true, 1.0),
    );
    rt.track_marks = true;
    rt.frame(0.0);

    let via_rt = {
        let paint = rt.paint_buffers_mut();
        (
            paint.instances.as_ptr(),
            paint.instances.len(),
            paint.marks.as_ptr(),
            paint.marks.len(),
            #[cfg(feature = "media")]
            paint.surfaces.as_ptr(),
            #[cfg(feature = "media")]
            paint.surfaces.len(),
        )
    };
    let via_core = {
        let paint = rt.core_mut().paint_buffers_mut();
        paint.images.set_animated_images_paused(true);
        (
            paint.instances.as_ptr(),
            paint.instances.len(),
            paint.marks.as_ptr(),
            paint.marks.len(),
            #[cfg(feature = "media")]
            paint.surfaces.as_ptr(),
            #[cfg(feature = "media")]
            paint.surfaces.len(),
        )
    };

    assert_eq!(via_core, via_rt);
    assert!(rt.images.animated_images_paused());
}

#[test]
fn compositor_frame_prepare_and_split_compile() {
    struct SplitCompositor;

    impl Compositor<ComposerState> for SplitCompositor {
        fn render(&mut self, f: &mut Frame<'_, ComposerState>) {
            let clear = f.rt.clear_color();
            f.prepare_ui();
            let custom = {
                let (state, paint) = f.rt.split_state_and_paint_mut();
                state.instance_count = paint.instances.len();
                state.mark_hits = paint.marks.len();
                f.ui.upload_images(f.device, f.queue, paint.images);
                #[cfg(feature = "media")]
                f.ui.prepare_surfaces(f.device, f.queue, paint.surfaces, f.size);
                f.ui.prepare(f.device, f.queue, paint.atlas, paint.instances, f.size);
                paint.instances.to_vec()
            };
            let _ranges = f.prepare_ui_lists(&[&custom]);
            f.ui.draw_with(f.encoder, f.target, clear, &mut |_pass, _site| {});
        }
    }

    fn assert_compositor<C: Compositor<ComposerState>>() {}
    assert_compositor::<SplitCompositor>();
}

#[test]
fn readonly_paint_getters_match_fields_and_runtime_core() {
    #[derive(Debug, PartialEq, Eq)]
    struct RawSlices {
        instances: (*const Instance, usize),
        marks: (*const u32, usize),
        #[cfg(feature = "media")]
        surfaces: (*const crate::native_surface::SurfaceDraw, usize),
    }

    fn inspect_readonly<S: 'static>(rt: &Runtime<S>) -> RawSlices {
        RawSlices {
            instances: (rt.instances().as_ptr(), rt.instances().len()),
            marks: (rt.marks().as_ptr(), rt.marks().len()),
            #[cfg(feature = "media")]
            surfaces: (rt.surfaces().as_ptr(), rt.surfaces().len()),
        }
    }

    let mut rt = Runtime::new(
        ComposerState::default(),
        sample_view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    assert!(!rt.instances().is_empty());
    assert!(
        rt.marks().is_empty(),
        "marks stay empty while track_marks is false"
    );
    #[cfg(feature = "media")]
    assert!(rt.surfaces().is_empty());

    rt.track_marks = true;
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    let via_rt = inspect_readonly(&rt);
    let via_core = {
        let core = rt.core();
        RawSlices {
            instances: (core.instances().as_ptr(), core.instances().len()),
            marks: (core.marks().as_ptr(), core.marks().len()),
            #[cfg(feature = "media")]
            surfaces: (core.surfaces().as_ptr(), core.surfaces().len()),
        }
    };
    let via_fields = RawSlices {
        instances: (rt.instances.as_ptr(), rt.instances.len()),
        marks: (rt.marks.as_ptr(), rt.marks.len()),
        #[cfg(feature = "media")]
        surfaces: (rt.surfaces.as_ptr(), rt.surfaces.len()),
    };

    assert_eq!(via_rt, via_fields);
    assert_eq!(via_core, via_fields);
    assert_eq!(rt.marks().len(), rt.instances().len());
    assert!(rt.marks().contains(&7));
    assert!(rt.marks().contains(&9));
}

#[test]
fn split_state_and_text_mut_allows_simultaneous_state_and_text_borrows() {
    #[repr(align(64))]
    struct OverAligned(u32);

    struct DropCounter(Rc<Cell<usize>>);

    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    let mut rt = Runtime::new(
        ComposerState::default(),
        sample_view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    {
        let (state, text) = rt.split_state_and_text_mut();
        text.atlas.invalidate();
        state.atlas_pages = text.atlas.page_count();
        crate::text::lend(text, || {
            state.instance_count = 42;
        });
    }

    assert_eq!(rt.state.instance_count, 42);
    assert!(rt.state.atlas_pages >= 1);
    assert!(rt.text.atlas.page_count() >= 1);

    let mut aligned = Runtime::new(
        OverAligned(5),
        empty_view,
        (80.0, 60.0),
        Env::new(true, 1.0),
    );
    aligned.frame(0.0);
    {
        let (state, text) = aligned.split_state_and_text_mut();
        text.atlas.invalidate();
        state.0 = text.atlas.page_count() as u32 + 10;
    }
    assert!(aligned.state.0 >= 11);

    let drops = Rc::new(Cell::new(0));
    {
        let mut counted = Runtime::new(
            DropCounter(Rc::clone(&drops)),
            empty_view,
            (80.0, 60.0),
            Env::new(true, 1.0),
        );
        counted.frame(0.0);
        let (state, text) = counted.split_state_and_text_mut();
        assert_eq!(state.0.get(), 0);
        text.atlas.invalidate();
    }
    assert_eq!(drops.get(), 1, "state with Drop must drop exactly once");
}

#[test]
fn animating_and_settled_getters_match_fields() {
    let mut rt = Runtime::new(
        ComposerState::default(),
        sample_view,
        (160.0, 90.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.animating());
    assert_eq!(rt.animating(), rt.animating);
    assert_eq!(rt.settled(), rt.settled);

    rt.update(|_, tx| tx.settle());
    rt.frame(1.0 / 60.0);
    assert!(rt.settled());
    assert_eq!(rt.settled(), rt.settled);

    rt.frame(1.0 / 60.0);
    assert!(!rt.settled());
    assert_eq!(rt.settled(), rt.settled);
}
