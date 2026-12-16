//! Deterministic IEEE-754 elementary math library for `f32` and `f64`.
//!
//! Every routine is `#![no_std]`, `#![forbid(unsafe_code)]`, and zero-dependency. Computations use
//! pure IEEE-754 binary floating-point and integer arithmetic with no platform `libm` calls and no
//! target-conditional fused multiply-add switching, so identical inputs yield bit-identical outputs
//! across x86-64, aarch64, and `wasm32` for all finite values, signed zeros, and infinities. Quiet
//! and signaling `NaN` sign bits and payloads are not canonicalized and follow IEEE-754's
//! unspecified payload semantics.
//!
//! - Rounding, bit inspection, and scaling (`floor`, `ceil`, `round`, `rint`, `roundeven`, `trunc`,
//!   `fabs`, `copysign`, `ldexp`, `scalbn`, `frexp`), plus `sqrt`, `fma`, and their `f32`
//!   counterparts are correctly rounded (0.5 ULP, IEEE-754 round-to-nearest-even).
//! - Transcendental routines use Cody-Waite and Payne-Hanek range reduction with double-double
//!   polynomial and Chebyshev minimax kernels, achieving under 1 ULP across their full IEEE-754
//!   domains including subnormals and large trigonometric arguments.

#![no_std]
#![forbid(unsafe_code)]

mod bits;
mod dd;
mod erf;
mod exp;
mod fma;
mod hyper;
mod invtrig;
mod log;
mod pow;
mod reduce;
mod roots;
mod trig;

pub use bits::ceil;
pub use bits::ceilf;
pub use bits::copysign;
pub use bits::copysignf;
pub use bits::fabs;
pub use bits::fabsf;
pub use bits::floor;
pub use bits::floorf;
pub use bits::frexp;
pub use bits::frexpf;
pub use bits::ldexp;
pub use bits::ldexpf;
pub use bits::rint;
pub use bits::rintf;
pub use bits::round;
pub use bits::roundeven;
pub use bits::roundevenf;
pub use bits::roundf;
pub use bits::scalbn;
pub use bits::scalbnf;
pub use bits::trunc;
pub use bits::truncf;
pub use erf::erf;
pub use erf::erff;
pub use exp::exp;
pub use exp::exp2;
pub use exp::exp2f;
pub use exp::expf;
pub use exp::expm1;
pub use exp::expm1f;
pub use fma::fma;
pub use fma::fmaf;
pub use hyper::cosh;
pub use hyper::coshf;
pub use hyper::sinh;
pub use hyper::sinhf;
pub use hyper::tanh;
pub use hyper::tanhf;
pub use invtrig::acos;
pub use invtrig::acosf;
pub use invtrig::asin;
pub use invtrig::asinf;
pub use invtrig::atan;
pub use invtrig::atan2;
pub use invtrig::atan2f;
pub use invtrig::atanf;
pub use log::ln;
pub use log::lnf;
pub use log::log;
pub use log::log10;
pub use log::log10f;
pub use log::log1p;
pub use log::log1pf;
pub use log::log2;
pub use log::log2f;
pub use log::logf;
pub use pow::pow;
pub use pow::powf;
pub use roots::cbrt;
pub use roots::cbrtf;
pub use roots::hypot;
pub use roots::hypotf;
pub use roots::sqrt;
pub use roots::sqrtf;
pub use trig::cos;
pub use trig::cosf;
pub use trig::sin;
pub use trig::sincos;
pub use trig::sincosf;
pub use trig::sinf;
pub use trig::tan;
pub use trig::tanf;
