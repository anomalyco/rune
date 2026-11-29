//! Finding the window that hosts a surface's layer.

#![allow(unsafe_code)]

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{ClassType, Message, define_class, msg_send};
use objc2_quartz_core::{CALayer, CALayerDelegate};

use super::surface::hosting_window;

define_class!(
    /// A layer delegate that isn't a view: it has no `window`.
    #[unsafe(super(NSObject))]
    #[name = "RuneGpuTestPlainLayerDelegate"]
    struct Plain;

    unsafe impl NSObjectProtocol for Plain {}
    unsafe impl CALayerDelegate for Plain {}
);

define_class!(
    /// A layer delegate standing in for a view, whose `window` is itself.
    #[unsafe(super(NSObject))]
    #[name = "RuneGpuTestHostingLayerDelegate"]
    struct Hosting;

    unsafe impl NSObjectProtocol for Hosting {}
    unsafe impl CALayerDelegate for Hosting {}

    impl Hosting {
        #[unsafe(method_id(window))]
        fn window(&self) -> Retained<NSObject> { Retained::into_super(self.retain()) }
    }
);

fn plain() -> Retained<Plain> {
    // SAFETY: `new` on an NSObject subclass with no ivars.
    unsafe { msg_send![Plain::class(), new] }
}

fn hosting() -> Retained<Hosting> {
    // SAFETY: as above.
    unsafe { msg_send![Hosting::class(), new] }
}

fn is(window: Option<Retained<NSObject>>, hosting: &Hosting) -> bool {
    window.is_some_and(|w| std::ptr::eq(Retained::as_ptr(&w).cast::<u8>(), (hosting as *const Hosting).cast()))
}

/// A delegate that isn't a view, such as an app's own layer delegate, is passed over on the way
/// up instead of being sent `window`, which it doesn't answer.
#[test]
fn a_delegate_without_a_window_is_skipped() {
    let (plain, hosting) = (plain(), hosting());
    let (layer, middle, root) = (CALayer::new(), CALayer::new(), CALayer::new());
    root.addSublayer(&middle);
    middle.addSublayer(&layer);
    layer.setDelegate(Some(ProtocolObject::from_ref(&*plain)));
    assert!(hosting_window(&layer).is_none(), "no ancestor has a window");
    root.setDelegate(Some(ProtocolObject::from_ref(&*hosting)));
    assert!(is(hosting_window(&layer), &hosting), "the view above the plain delegate hosts the layer");
}

/// The nearest view wins, as before: its own layer's, or the first one above.
#[test]
fn the_nearest_view_hosts_the_layer() {
    let (near, far) = (hosting(), hosting());
    let (layer, root) = (CALayer::new(), CALayer::new());
    assert!(hosting_window(&layer).is_none(), "a lone layer has no window");
    root.addSublayer(&layer);
    root.setDelegate(Some(ProtocolObject::from_ref(&*far)));
    assert!(is(hosting_window(&layer), &far));
    layer.setDelegate(Some(ProtocolObject::from_ref(&*near)));
    assert!(is(hosting_window(&layer), &near));
}
