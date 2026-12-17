//! `vertex_attr_array!` and `include_wgsl!` macros for vertex layouts and WGSL shaders.

/// Produces a `[VertexAttribute; N]` array with tightly packed sequential offsets.
#[macro_export]
macro_rules! vertex_attr_array {
    ($($location:expr => $format:ident),* $(,)?) => {
        $crate::_vertex_attr_array_helper!([] ; 0u64; $($location => $format ,)*)
    };
}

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

/// Includes a WGSL shader file at compile time.
#[macro_export]
macro_rules! include_wgsl {
    ($($token:tt)*) => {{
        $crate::ShaderModuleDescriptor {
            label: Some($($token)*),
            source: $crate::ShaderSource::Wgsl(::std::borrow::Cow::Borrowed(include_str!($($token)*))),
        }
    }};
}
