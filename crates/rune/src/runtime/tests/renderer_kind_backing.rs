use super::*;
use crate::RendererKind;
use crate::pixels::{Backing, Pixels};

struct State {
    first: Pixels,
    second: Pixels,
    show_second: bool,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let mut root = col().size(64.0, 64.0).child(el().key("first").size(16.0, 16.0).pixels(&s.first));
    if s.show_second {
        root = root.child(el().key("second").size(16.0, 16.0).pixels(&s.second));
    }
    root
}

fn solid(rgba: [u8; 4]) -> Pixels {
    let px = Pixels::new();
    px.set(16, 16, rgba.repeat(16 * 16));
    px
}

/// The pixel at the top-left of each drawn image's atlas slot, read from the atlas's own CPU copy
/// of its page (what the CPU painter reads), in paint order.
fn cpu_pixels<S>(rt: &Runtime<S>) -> Vec<[u8; 4]> {
    rt.instances
        .iter()
        .filter(|q| q.params[1] == KIND_IMAGE)
        .map(|q| {
            let page = &rt.images.pages[q.params[0] as usize];
            let at = ((q.uv[1] as u32 * page.width + q.uv[0] as u32) * 4) as usize;
            page.data().get(at..at + 4).map_or([0; 4], |p| p.try_into().unwrap())
        })
        .collect()
}

#[test]
fn renderer_kind_sets_the_image_atlas_backing_so_cpu_frames_keep_their_pixels() {
    let (red, green) = ([220, 40, 30, 255], [30, 210, 60, 255]);
    let state = State { first: solid(red), second: solid(green), show_second: false };
    let mut rt = Runtime::new(state, view, (64.0, 64.0), Env::new(true, 1.0));

    // A GPU window: the atlas keeps no CPU copy of its pages.
    rt.set_renderer_kind(RendererKind::Gpu);
    assert_eq!(rt.images.backing(), Backing::Gpu);
    rt.frame(0.0);
    assert_eq!(rt.images.cpu_bytes(), 0, "a GPU-backed atlas places its images without CPU page copies");

    // Back on the CPU (a failed hand-over, a window reopened CPU-first): the images it already
    // placed get their pixels again, and the CPU painter doesn't draw them blank.
    rt.set_renderer_kind(RendererKind::Cpu);
    assert_eq!(rt.images.backing(), Backing::Cpu);
    rt.frame(0.0);
    assert_eq!(cpu_pixels(&rt), vec![red]);

    // An image decoded and placed while on the CPU keeps its pixels too.
    rt.update(|s, _| s.show_second = true);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert_eq!(rt.images.backing(), Backing::Cpu);
    assert_eq!(cpu_pixels(&rt), vec![red, green]);

    // Asking for the CPU again changes nothing.
    rt.set_renderer_kind(RendererKind::Cpu);
    rt.frame(0.0);
    assert_eq!(rt.images.backing(), Backing::Cpu);
    assert_eq!(cpu_pixels(&rt), vec![red, green]);

    // To the GPU again: the CPU copies go.
    rt.set_renderer_kind(RendererKind::Gpu);
    assert_eq!(rt.images.backing(), Backing::Gpu);
    assert_eq!(rt.images.cpu_bytes(), 0);
}
