#version 450

// Per-vertex inputs (32 bytes, matching Rust `GpuVertex`).
layout(location = 0) in ivec2 inPosHires;   // 4-bit fixed-point screen coords (x*16, y*16)
layout(location = 1) in int   inDepth24;    // 24-bit DS depth (0..=0xFFFFFF)
layout(location = 2) in float inWClip;      // Clip-space W (>= 1.0) for perspective correction
layout(location = 3) in uvec4 inColorPoly;  // rgb = 9-bit color (0..=511), w = poly_idx
layout(location = 4) in ivec2 inTexCoords;  // 12.4 fixed-point texel coords

layout(location = 0) out vec3 vColor;
layout(location = 1) out vec2 vTexCoord;
layout(location = 2) out float vDepthPersp;
layout(location = 3) noperspective out float vDepthLinear;
layout(location = 4) flat out uint vPolyIdx;

void main() {
    float ndc_x = (float(inPosHires.x) / (256.0 * 16.0)) * 2.0 - 1.0;
    float ndc_y = (float(inPosHires.y) / (192.0 * 16.0)) * 2.0 - 1.0;
    float depth_norm = clamp(float(inDepth24) / 16777216.0, 0.0, 1.0);
    float w = max(inWClip, 1.0);

    gl_Position = vec4(ndc_x * w, ndc_y * w, depth_norm * w, w);

    // 9-bit vertex color (0..=511) -> 6-bit DS color (0.0..=63.0).
    vColor = vec3(inColorPoly.rgb) / 8.0;
    // 12.4 fixed-point -> texel units.
    vTexCoord = vec2(inTexCoords) / 16.0;
    vDepthPersp = depth_norm;
    vDepthLinear = depth_norm;
    vPolyIdx = inColorPoly.w;
}
