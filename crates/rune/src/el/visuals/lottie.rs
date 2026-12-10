//! Element constructors for playing Lottie (Bodymovin JSON) animations on Rune's retained
//! [`VectorScene`](crate::VectorScene) / [`LottieControl`](crate::LottieControl) pipeline.

use std::sync::Arc;

use crate::{El, LottieAnimation, LottieControl, VectorFit, canvas_with, canvas_with_live};

/// Paints a controlled [`LottieAnimation`] fitted inside layout bounds using
/// [`VectorFit::Contain`] with zero view rebuilds on frame updates.
///
/// Sets accessible role to `"image"` (inherited from [`canvas_with_live`]) and defaults the
/// accessible name to the Lottie file's `nm` composition name when present. Callers can override
/// the accessible name with [`El::label`] or mark decorative animations with [`El::a11y_hidden`].
pub fn lottie(control: &LottieControl) -> El {
    lottie_fit(control, VectorFit::Contain)
}

/// Like [`lottie`], placing the animation inside layout bounds with explicit [`VectorFit`].
pub fn lottie_fit(control: &LottieControl, fit: VectorFit) -> El {
    let ctrl = control.clone();
    let default_name = ctrl.animation().name().map(str::to_owned);
    let el = canvas_with_live(control.rev(), move |size, _, mut buf| {
        ctrl.sample_into_in(size, fit, &mut buf);
        buf
    });
    match default_name {
        Some(name) => el.label(name),
        None => el,
    }
}

/// Paints a single static frame of a parsed [`LottieAnimation`] at `time_secs`, fitted inside
/// layout bounds with `fit`.
///
/// Sets accessible role to `"image"` and defaults the accessible name to the Lottie file's `nm`
/// composition name when present.
pub fn lottie_static(animation: Arc<LottieAnimation>, time_secs: f64, fit: VectorFit) -> El {
    let default_name = animation.name().map(str::to_owned);
    let el = canvas_with(move |size, _| animation.sample_shape_in(size, time_secs, fit));
    match default_name {
        Some(name) => el.label(name),
        None => el,
    }
}
