#version 450

layout(location = 0) in vec2 vUv;
layout(location = 0) out vec4 outColor;

layout(std140, binding = 0) uniform Uniforms3d {
    uint disp_cnt;
    uint clear_attr1;
    uint clear_attr2;
    uint alpha_ref;
    uint fog_color;
    uint fog_offset;
    uint fog_shift;
    uint scale;
    uint tex_filter;
    uint pass_flags;
    uint pad0;
    uint pad1;
    uvec4 toon_table[8];
    uvec4 edge_table[2];
    uvec4 fog_table[9];
} u;

layout(binding = 1) uniform sampler2D colorTex;
layout(binding = 2) uniform usampler2D attrTex;
layout(binding = 3) uniform sampler2D depthTex;

uint c5to6(uint c) {
    return (c == 0u) ? 0u : ((c << 1) | 1u);
}

uint read_edge(uint idx) {
    uvec4 v = u.edge_table[idx >> 2];
    uint lane = idx & 3u;
    return (lane == 0u) ? v.x : ((lane == 1u) ? v.y : ((lane == 2u) ? v.z : v.w));
}

uint read_fog(uint idx) {
    uvec4 v = u.fog_table[idx >> 2];
    uint lane = idx & 3u;
    return (lane == 0u) ? v.x : ((lane == 1u) ? v.y : ((lane == 2u) ? v.z : v.w));
}

void main() {
    ivec2 coord = ivec2(gl_FragCoord.xy);
    ivec2 dims = textureSize(colorTex, 0);

    vec4 col = texelFetch(colorTex, coord, 0);
    uint attr = texelFetch(attrTex, coord, 0).r;
    float depth_f = texelFetch(depthTex, coord, 0).r;

    // 1. DS 8-color Edge Marking (DISP3DCNT bit 5).
    if ((u.disp_cnt & (1u << 5)) != 0u && (attr & (1u << 7)) != 0u) {
        uint poly_id = attr & 0x3Fu;
        int step_px = int(max(u.scale, 1u));
        ivec2 c_l = clamp(coord + ivec2(-step_px, 0), ivec2(0), dims - 1);
        ivec2 c_r = clamp(coord + ivec2( step_px, 0), ivec2(0), dims - 1);
        ivec2 c_u = clamp(coord + ivec2(0, -step_px), ivec2(0), dims - 1);
        ivec2 c_d = clamp(coord + ivec2(0,  step_px), ivec2(0), dims - 1);

        bool is_edge = false;
        if ((texelFetch(attrTex, c_l, 0).r & 0x3Fu) != poly_id && depth_f < texelFetch(depthTex, c_l, 0).r) is_edge = true;
        if ((texelFetch(attrTex, c_r, 0).r & 0x3Fu) != poly_id && depth_f < texelFetch(depthTex, c_r, 0).r) is_edge = true;
        if ((texelFetch(attrTex, c_u, 0).r & 0x3Fu) != poly_id && depth_f < texelFetch(depthTex, c_u, 0).r) is_edge = true;
        if ((texelFetch(attrTex, c_d, 0).r & 0x3Fu) != poly_id && depth_f < texelFetch(depthTex, c_d, 0).r) is_edge = true;

        if (is_edge) {
            uint ec = read_edge(poly_id >> 3);
            col.rgb = vec3(
                float(c5to6(ec & 0x1Fu)),
                float(c5to6((ec >> 5) & 0x1Fu)),
                float(c5to6((ec >> 10) & 0x1Fu))
            ) / 63.0;
        }
    }

    // 2. DS 32-entry Depth Fog (DISP3DCNT bit 7).
    if ((u.disp_cnt & (1u << 7)) != 0u && (attr & (1u << 6)) != 0u) {
        uint z = uint(clamp(depth_f * 16777216.0, 0.0, 16777215.0));
        uint density_id = 0u;
        uint density_frac = 0u;
        if (z >= u.fog_offset) {
            uint dz = ((z - u.fog_offset) >> 2) << u.fog_shift;
            uint id = dz >> 17;
            if (id >= 32u) {
                density_id = 32u;
                density_frac = 0u;
            } else {
                density_id = id;
                density_frac = dz & 0x1FFFFu;
            }
        }
        uint d0 = read_fog(density_id);
        uint d1 = read_fog(density_id + 1u);
        uint density = (d0 * (0x20000u - density_frac) + d1 * density_frac) >> 17;
        if (density >= 127u) {
            density = 128u;
        }
        float f = float(density) / 128.0;

        vec3 fog_rgb = vec3(
            float(c5to6(u.fog_color & 0x1Fu)),
            float(c5to6((u.fog_color >> 5) & 0x1Fu)),
            float(c5to6((u.fog_color >> 10) & 0x1Fu))
        ) / 63.0;
        float fog_a = float((u.fog_color >> 16) & 0x1Fu) / 31.0;

        if ((u.disp_cnt & (1u << 6)) == 0u) {
            col.rgb = mix(col.rgb, fog_rgb, f);
        }
        col.a = mix(col.a, fog_a, f);
    }

    outColor = col;
}
