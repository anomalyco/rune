//! Public-API test verifying `rune::AsHostedNativeView` is re-exported and usable as a trait bound
//! (including as a trait object via `?Sized`) for `El::native_view` and `El::native_view_under`.

use rune::{AsHostedNativeView, El, Env, NativeView, Runtime, col, el};

fn wrap_above<V: AsHostedNativeView + ?Sized>(view: &V) -> El {
    el().size(120.0, 80.0).native_view(view)
}

fn wrap_under<V: AsHostedNativeView + ?Sized>(view: &V) -> El {
    el().size(120.0, 80.0).native_view_under(view)
}

#[test]
fn as_hosted_native_view_is_reexported_and_usable_as_bound() {
    let above = NativeView::new();
    let under = NativeView::new();
    let mut rt = Runtime::new(
        (above, under),
        |(a, u), _| {
            let dyn_under: &dyn AsHostedNativeView = u;
            col().size(200.0, 200.0).child(wrap_above(a)).child(wrap_under(dyn_under))
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.native_views().len(), 2);
}
