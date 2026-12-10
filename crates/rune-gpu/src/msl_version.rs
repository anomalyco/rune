//! Metal Shading Language (MSL) version selection and compiler-rejection fallback policy for
//! Rune's native Metal backend.
//!
//! Metal 3+ GPUs (Apple Silicon, AMD Vega/RDNA) use the full OS-matching MSL standard (`4.0` on
//! macOS 26+, `3.2` on macOS 15, `3.1` on macOS 14, `3.0` on macOS 13, `2.4` on macOS 12, `2.3`
//! on macOS 11 and earlier). Legacy Metal 2 GPUs (`!supportsFamily(MTLGPUFamily::Metal3)`, such as
//! Intel Iris Pro / UHD and older AMD GCN cards) cap their initial standard at MSL `3.1` so macOS
//! 15+ systems running older per-GPU compiler stacks (including OpenCore Legacy Patcher) do not
//! fail shader compilation on `-std=metal3.2` or `-std=metal4.0`.
//!
//! If `MTLDevice::newLibraryWithSource:options:error:` still rejects the requested language
//! standard (for example on an even older compiler stack supporting only `3.0`, `2.4`, or `2.3`),
//! [`compile_with_fallback`] steps down monotonically through [`MSL_VERSIONS`] down to `(2, 3)`
//! (the same baseline Rune's precompiled wgpu uber shader uses) so the caller can cache the lower
//! version once per device.

use std::fmt::Write;

/// Highest initial MSL version requested on devices that do not support `MTLGPUFamily::Metal3`.
pub(crate) const METAL2_MAX_MSL: (u8, u8) = (3, 1);

/// Minimum MSL version required to load `builtin_native.metallib` (precompiled with `-std=metal3.0`).
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(dead_code))]
pub(crate) const BUILTIN_MIN_MSL: (u8, u8) = (3, 0);

/// Supported MSL versions in descending preference order for runtime fallback.
pub(crate) const MSL_VERSIONS: [(u8, u8); 6] = [
    (4, 0),
    (3, 2),
    (3, 1),
    (3, 0),
    (2, 4),
    (2, 3),
];

/// Parses the major version number from `kern.osproductversion` (for example `"15.8.3"` -> `15`).
/// Returns `0` when the string is empty or unparseable.
pub(crate) fn parse_os_major(version: &str) -> u32 {
    version
        .split('.')
        .next()
        .and_then(|major| major.trim().parse().ok())
        .unwrap_or(0)
}

/// Maps an iOS/iPadOS/tvOS major OS version onto the matching macOS major version scale used by
/// [`select_msl_version`]. Numbering meets at 26; earlier, iOS 18..=15 align with macOS 15..=12.
#[cfg_attr(all(not(test), target_os = "macos"), allow(dead_code))]
pub(crate) const fn normalize_ios_major(ios_major: u32) -> u32 {
    match ios_major {
        26.. => ios_major,
        18..=25 => 15,
        17 => 14,
        16 => 13,
        15 => 12,
        1..=14 => 11,
        0 => 0,
    }
}

/// Selects the initial MSL `(major, minor)` version for a normalized macOS major version and
/// whether the `MTLDevice` supports `MTLGPUFamily::Metal3`.
pub(crate) const fn select_msl_version(os_major: u32, supports_metal3: bool) -> (u8, u8) {
    let os_msl = match os_major {
        26.. => (4, 0),
        15..=25 => (3, 2),
        14 => (3, 1),
        13 | 0 => (3, 0),
        12 => (2, 4),
        1..=11 => (2, 3),
    };
    if !supports_metal3 && encode_msl_version(os_msl) > encode_msl_version(METAL2_MAX_MSL) {
        METAL2_MAX_MSL
    } else {
        os_msl
    }
}

/// Packs `(major, minor)` into a `u16` whose numeric ordering matches lexicographic version order,
/// enabling lock-free monotonic lowering with `AtomicU16::fetch_min`.
pub(crate) const fn encode_msl_version(lang: (u8, u8)) -> u16 {
    ((lang.0 as u16) << 8) | (lang.1 as u16)
}

/// Unpacks a value produced by [`encode_msl_version`].
pub(crate) const fn decode_msl_version(raw: u16) -> (u8, u8) {
    ((raw >> 8) as u8, (raw & 0xff) as u8)
}

/// Yields `start` followed by every version in [`MSL_VERSIONS`] strictly lower than `start`.
pub(crate) fn fallback_sequence(start: (u8, u8)) -> impl Iterator<Item = (u8, u8)> {
    std::iter::once(start).chain(
        MSL_VERSIONS
            .into_iter()
            .filter(move |&candidate| candidate < start),
    )
}

fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    let needle = needle.as_bytes();
    if needle.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

/// Whether a Metal compiler error string indicates that the requested MSL language version was
/// rejected rather than a syntax or semantic error in the shader source itself.
pub(crate) fn is_version_rejection(error: &str) -> bool {
    (contains_ascii_ignore_case(error, "invalid value")
        && contains_ascii_ignore_case(error, "-std="))
        || contains_ascii_ignore_case(error, "compiler failed to build request")
        || (contains_ascii_ignore_case(error, "language version")
            && (contains_ascii_ignore_case(error, "invalid")
                || contains_ascii_ignore_case(error, "unsupported")
                || contains_ascii_ignore_case(error, "not supported")))
}

/// Metal compiler rejection details kept behind a cold heap allocation inside [`AttemptError`].
pub(crate) struct CompileAttemptError {
    pub(crate) raw: String,
    pub(crate) formatted: String,
}

/// Outcome of a single MSL version attempt inside [`compile_with_fallback`].
pub(crate) enum AttemptError {
    /// Naga failed to translate WGSL for this MSL version (for example, a shader feature requires
    /// a newer language standard). Stops downgrading immediately.
    Translate(Box<String>),
    /// Metal rejected the translated MSL source.
    Compile(Box<CompileAttemptError>),
}

impl AttemptError {
    #[cold]
    #[inline(never)]
    pub(crate) fn translate(msg: impl Into<String>) -> Self {
        Self::Translate(Box::new(msg.into()))
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn compile(raw: impl Into<String>, formatted: impl Into<String>) -> Self {
        Self::Compile(Box::new(CompileAttemptError {
            raw: raw.into(),
            formatted: formatted.into(),
        }))
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<AttemptError>() == 16);
    assert!(std::mem::size_of::<Result<(), AttemptError>>() == 16);
};

/// Annotates `first` with any lower MSL versions that were also rejected.
pub(crate) fn format_fallback_error(mut first: String, tried_lower: &[(u8, u8)]) -> String {
    if tried_lower.is_empty() {
        return first;
    }
    first.reserve(" (also rejected MSL )".len() + tried_lower.len() * 6);
    first.push_str(" (also rejected MSL ");
    for (i, &(major, minor)) in tried_lower.iter().enumerate() {
        if i > 0 {
            first.push_str(", ");
        }
        write!(first, "{major}.{minor}").ok();
    }
    first.push(')');
    first
}

/// Runs `try_version` starting at `start`, stepping down through [`fallback_sequence`] only when
/// Metal rejects the requested language version ([`is_version_rejection`]).
///
/// Returns `(value, used_lang)` on the first success so callers can cache `used_lang` when
/// `used_lang < start`.
pub(crate) fn compile_with_fallback<T>(
    start: (u8, u8),
    mut try_version: impl FnMut((u8, u8)) -> Result<T, AttemptError>,
) -> Result<(T, (u8, u8)), String> {
    let mut first_error: Option<String> = None;
    let mut tried_lower = Vec::new();
    for lang in fallback_sequence(start) {
        match try_version(lang) {
            Ok(value) => return Ok((value, lang)),
            Err(AttemptError::Translate(err)) => {
                return Err(match first_error {
                    Some(first) => format_fallback_error(first, &tried_lower),
                    None => *err,
                });
            }
            Err(AttemptError::Compile(err)) => {
                let CompileAttemptError { raw, formatted } = *err;
                let is_rejection = is_version_rejection(&raw);
                match &first_error {
                    None => {
                        if !is_rejection {
                            return Err(formatted);
                        }
                        first_error = Some(formatted);
                    }
                    Some(first) => {
                        if !is_rejection {
                            return Err(format!(
                                "{formatted} (after downgrading from MSL {}.{} to {}.{}; initial error: {first})",
                                start.0, start.1, lang.0, lang.1,
                            ));
                        }
                        tried_lower.push(lang);
                    }
                }
            }
        }
    }
    Err(format_fallback_error(
        first_error.unwrap_or_else(|| format!("Metal rejected MSL {}.{}", start.0, start.1)),
        &tried_lower,
    ))
}

#[cfg(test)]
#[path = "msl_version_tests.rs"]
mod tests;
