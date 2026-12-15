//! `vertex_attr_array!` macro matching `wgpu::vertex_attr_array!` offset computation.

/// Produces a `[VertexAttribute; N]` array with tightly packed sequential offsets.
#[cfg(not(wgpu_backend))]
#[macro_export]
macro_rules! vertex_attr_array {
    ($($location:expr => $format:ident),* $(,)?) => {
        $crate::_vertex_attr_array_helper!([] ; 0u64; $($location => $format ,)*)
    };
}

#[cfg(not(wgpu_backend))]
#[doc(hidden)]
#[macro_export]
macro_rules! _vertex_attr_array_helper {
    ([$($t:expr,)*] ; $off:expr ;) => { [$($t,)*] };
    ([$($t:expr,)*] ; $off:expr ; $location:expr => $format:ident, $($ll:expr => $ii:ident ,)*) => {
        $crate::_vertex_attr_array_helper!(
            [$($t,)*
            $crate::VertexAttribute {
                format: $crate::VertexFormat::$format,
                offset: $off,
                shader_location: $location,
            },];
            $off + $crate::VertexFormat::$format.size();
            $($ll => $ii ,)*
        )
    };
}

/// Includes a WGSL shader file at compile time, matching `wgpu::include_wgsl!`.
#[cfg(not(wgpu_backend))]
#[macro_export]
macro_rules! include_wgsl {
    ($($token:tt)*) => {{
        $crate::ShaderModuleDescriptor {
            label: Some($($token)*),
            source: $crate::ShaderSource::Wgsl(::std::borrow::Cow::Borrowed(include_str!($($token)*))),
        }
    }};
}

#[cfg(test)]
#[allow(unused_macros)]
macro_rules! types_vertex_attr_array {
    ($($location:expr => $format:ident),* $(,)?) => {
        crate::types::macros::types_vertex_attr_array_helper!([] ; 0u64; $($location => $format ,)*)
    };
}

#[cfg(test)]
#[allow(unused_macros)]
macro_rules! types_vertex_attr_array_helper {
    ([$($t:expr,)*] ; $off:expr ;) => { [$($t,)*] };
    ([$($t:expr,)*] ; $off:expr ; $location:expr => $format:ident, $($ll:expr => $ii:ident ,)*) => {
        crate::types::macros::types_vertex_attr_array_helper!(
            [$($t,)*
            crate::types::VertexAttribute {
                format: crate::types::VertexFormat::$format,
                offset: $off,
                shader_location: $location,
            },];
            $off + crate::types::VertexFormat::$format.size();
            $($ll => $ii ,)*
        )
    };
}

#[cfg(test)]
pub(crate) use {types_vertex_attr_array, types_vertex_attr_array_helper};
