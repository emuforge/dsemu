#version 450

layout(location = 0) in vec2 vUv;

layout(location = 0) out vec4 outColor;
layout(location = 1) out uint outAttr;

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
    uvec4 toon_table[8];      // 32 entries packed as u16 pairs (16 per uvec4? No: 1 u32 per entry -> 8 uvec4 = 32 u32)
    uvec4 edge_table[2];      // 8 u32 entries
    uvec4 fog_table[9];       // 34 u32 entries (36 slots)
} u;

layout(std430, binding = 1) readonly buffer TexVram {
    uint data[];
} tex_vram;

uint read_tex_u16(uint byte_addr) {
    uint word = tex_vram.data[(byte_addr & 0x7FFFEu) >> 2];
    return ((byte_addr & 2u) != 0u) ? (word >> 16) : (word & 0xFFFFu);
}

uint c5to6(uint c) {
    return (c == 0u) ? 0u : ((c << 1) | 1u);
}

void main() {
    uint poly_id = (u.clear_attr1 >> 24) & 0x3Fu;

    if ((u.disp_cnt & (1u << 14)) != 0u) {
        // Clear Image bitmap from Texture VRAM Slot 2 (0x40000 color) + Slot 3 (0x60000 depth/fog).
        uint px = clamp(uint(vUv.x * 256.0), 0u, 255u);
        uint py = clamp(uint(vUv.y * 192.0), 0u, 191u);
        uint xoff = (((u.clear_attr2 >> 16) & 0xFFu) + px) & 0xFFu;
        uint yoff = (((u.clear_attr2 >> 24) & 0xFFu) + py) & 0xFFu;
        uint off = (yoff << 9) + (xoff << 1);

        uint val2 = read_tex_u16(0x40000u + off);
        uint val3 = read_tex_u16(0x60000u + off);

        uint r6 = c5to6(val2 & 0x1Fu);
        uint g6 = c5to6((val2 >> 5) & 0x1Fu);
        uint b6 = c5to6((val2 >> 10) & 0x1Fu);
        uint a5 = ((val2 & 0x8000u) != 0u) ? 31u : 0u;
        uint z24 = ((val3 & 0x7FFFu) * 0x200u) + 0x1FFu;
        uint fog_bit = ((val3 & 0x8000u) != 0u) ? (1u << 6) : 0u;

        outColor = vec4(float(r6) / 63.0, float(g6) / 63.0, float(b6) / 63.0, float(a5) / 31.0);
        outAttr = poly_id | fog_bit | ((a5 > 0u) ? (1u << 8) : 0u);
        gl_FragDepth = float(z24) / 16777216.0;
    } else {
        uint r6 = c5to6(u.clear_attr1 & 0x1Fu);
        uint g6 = c5to6((u.clear_attr1 >> 5) & 0x1Fu);
        uint b6 = c5to6((u.clear_attr1 >> 10) & 0x1Fu);
        uint a5 = (u.clear_attr1 >> 16) & 0x1Fu;
        uint z24 = ((u.clear_attr2 & 0x7FFFu) * 0x200u) + 0x1FFu;
        uint fog_bit = ((u.clear_attr1 & 0x8000u) != 0u) ? (1u << 6) : 0u;

        outColor = vec4(float(r6) / 63.0, float(g6) / 63.0, float(b6) / 63.0, float(a5) / 31.0);
        outAttr = poly_id | fog_bit | ((a5 > 0u) ? (1u << 8) : 0u);
        gl_FragDepth = float(z24) / 16777216.0;
    }
}
