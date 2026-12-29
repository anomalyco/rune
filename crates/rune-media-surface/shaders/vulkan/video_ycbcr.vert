#version 450
// Direct-sampled Vulkan YCbCr / VkExternalFormatANDROID vertex shader for SurfaceRenderer.
// Matches `src/native_surface/video.wgsl` (`vs`) and `rune-gpu`'s negative-height Vulkan viewport.
// Regenerate `video_ycbcr_vs.spv` with:
//   glslc --target-env=vulkan1.0 -O -fshader-stage=vert video_ycbcr.vert -o video_ycbcr_vs.spv

layout(std140, set = 0, binding = 0) uniform Uniforms {
    vec4 viewport;
    vec4 node;
    vec4 image;
    vec4 radii;
    vec4 clip;
    uvec4 fade;
    vec4 color;
    vec4 sampling;
    vec4 orient;
    vec4 hdr;
    vec4 crop;
} u;

out gl_PerVertex {
    vec4 gl_Position;
};

void main() {
    vec2 corner = vec2(float(gl_VertexIndex & 1), float(gl_VertexIndex >> 1));
    vec2 p = u.node.xy + corner * u.node.zw;
    vec2 local = p - u.viewport.zw;
    gl_Position = vec4(
        local.x / u.viewport.x * 2.0 - 1.0,
        1.0 - local.y / u.viewport.y * 2.0,
        0.0,
        1.0
    );
}
