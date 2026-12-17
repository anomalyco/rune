use std::f32::consts::FRAC_PI_2;

use super::{Scene, Target, paint};

#[test]
fn rotated_text_label_paints_on_the_cpu() {
    use crate::{Cx, El, Env, Runtime, col, row, text};
    fn view(rotate: &bool, _: &mut Cx<bool>) -> El {
        let label = text("Time");
        // In a row, the label is only as wide as its text, so it turns about the text's centre.
        col().padding(24.0).child(row().child(if *rotate { label.rotate(FRAC_PI_2) } else { label }))
    }
    // The extent of the pixels that aren't the clear colour: (width, height).
    let extent = |rotate: bool| {
        let (w, h) = (200u32, 120u32);
        let mut rt = Runtime::new(rotate, view, (w as f32, h as f32), Env::new(true, 1.0));
        super::attach_text(&mut rt.text.atlas);
        rt.frame(0.0);
        super::fill_masks(&mut rt.text.atlas, 1);
        let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), rt.clear_color());
        assert_eq!(scene.needs_gpu(), None, "rotate = {rotate}");
        let mut px = vec![0u8; (w * h * 4) as usize];
        paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("the CPU paints the frame");
        let bg = [px[0], px[1], px[2], px[3]];
        let mut b = [u32::MAX, u32::MAX, 0, 0];
        for y in 0..h {
            for x in 0..w {
                let at = ((y * w + x) * 4) as usize;
                if px[at..at + 4] != bg { b = [b[0].min(x), b[1].min(y), b[2].max(x + 1), b[3].max(y + 1)]; }
            }
        }
        assert!(b[2] > b[0], "rotate = {rotate}: the label drew");
        (b[2] - b[0], b[3] - b[1])
    };
    let (upright, rotated) = (extent(false), extent(true));
    assert!(upright.0 > upright.1, "{upright:?}");
    assert!(rotated.1 > rotated.0, "{rotated:?}");
    assert!(rotated.0.abs_diff(upright.1) <= 1 && rotated.1.abs_diff(upright.0) <= 1, "{upright:?} turned is {rotated:?}");
}
