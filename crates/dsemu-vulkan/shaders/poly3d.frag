#version 450

layout(location = 0) in vec3 vColor;
layout(location = 1) in vec2 vTexCoord;
layout(location = 2) in float vDepthPersp;
layout(location = 3) noperspective in float vDepthLinear;
layout(location = 4) flat in uint vPolyIdx;

layout(location = 0) out vec4 outColor;
layout(location = 1) out uint outAttr;

layout(push_constant) uniform PushConstants {
    uint pass_mode;   // 0 = opaque, 1 = shadow_mask, 2 = shadow_poly, 3 = translucent
    uint alpha_blend; // 1 = blend enabled, 0 = replace
} pc;

layout(std140, binding = 0) uniform Uniforms3d {
    uint disp_cnt;
    uint clear_attr1;
    uint clear_attr2;
    uint alpha_ref;
    uint fog_color;
    uint fog_offset;
    uint fog_shift;
    uint scale;
    uint tex_filter;  // 0 = nearest, 1 = bilinear, 2 = aniso 4x, 3 = aniso 16x
    uint pass_flags;
    uint pad0;
    uint pad1;
    uvec4 toon_table[8];
    uvec4 edge_table[2];
    uvec4 fog_table[9];
} u;

layout(std430, binding = 1) readonly buffer TexVram {
    uint data[];
} tex_vram;

layout(std430, binding = 2) readonly buffer TexPalVram {
    uint data[];
} tex_pal;

struct GpuPolygon {
    uint attr;
    uint tex_param;
    uint tex_palette;
    uint flags; // bit 0 = w_buffer, bit 1 = wireframe, bit 2 = depth_equal
};

layout(std430, binding = 3) readonly buffer Polygons {
    GpuPolygon polys[];
} poly_buf;

layout(binding = 4) uniform usampler2D opaqueAttrTex;

uint read_tex_u8(uint byte_addr) {
    uint a = byte_addr & 0x7FFFFu;
    uint word = tex_vram.data[a >> 2];
    return (word >> ((a & 3u) * 8u)) & 0xFFu;
}

uint read_tex_u16(uint byte_addr) {
    uint a = byte_addr & 0x7FFFEu;
    uint word = tex_vram.data[a >> 2];
    return ((a & 2u) != 0u) ? (word >> 16) : (word & 0xFFFFu);
}

uint read_pal_u16(uint byte_addr) {
    uint a = byte_addr & 0x1FFFEu;
    uint word = tex_pal.data[a >> 2];
    return ((a & 2u) != 0u) ? (word >> 16) : (word & 0xFFFFu);
}

uint read_toon(uint idx) {
    uvec4 v = u.toon_table[idx >> 2];
    uint lane = idx & 3u;
    return (lane == 0u) ? v.x : ((lane == 1u) ? v.y : ((lane == 2u) ? v.z : v.w));
}

uint c5to6(uint c) {
    return (c == 0u) ? 0u : ((c << 1) | 1u);
}

int wrap_coord(int c, int size, int mask, bool rep, bool flip) {
    if (rep) {
        if (flip && ((c & size) != 0)) {
            return mask - (c & mask);
        }
        return c & mask;
    }
    return clamp(c, 0, mask);
}

// Decodes one DS texel at integer texel coords (s_in, t_in) -> uvec4(r6, g6, b6, a5).
uvec4 decode_texel(uint texparam, uint texpal_reg, uint fmt, int s_in, int t_in) {
    uint w_shift = 3u + ((texparam >> 20) & 7u);
    int w = 1 << w_shift;
    int h = 8 << ((texparam >> 23) & 7u);
    int s = wrap_coord(s_in, w, w - 1, (texparam & (1u << 16)) != 0u, (texparam & (1u << 18)) != 0u);
    int t = wrap_coord(t_in, h, h - 1, (texparam & (1u << 17)) != 0u, (texparam & (1u << 19)) != 0u);

    uint vram_base = (texparam & 0xFFFFu) << 3;
    uint pal_base = (fmt == 2u) ? (texpal_reg << 3) : (texpal_reg << 4);
    uint alpha0 = ((texparam & (1u << 29)) != 0u) ? 0u : 31u;
    uint idx = uint((t << w_shift) + s);

    uint color = 0u;
    uint alpha = 0u;

    if (fmt == 1u) {
        // A3I5
        uint px = read_tex_u8(vram_base + idx);
        color = read_pal_u16(pal_base + ((px & 0x1Fu) << 1));
        alpha = ((px >> 3) & 0x1Cu) + (px >> 6);
    } else if (fmt == 2u) {
        // 4-color
        uint px = (read_tex_u8(vram_base + (idx >> 2)) >> ((uint(s) & 3u) << 1)) & 3u;
        color = read_pal_u16(pal_base + (px << 1));
        alpha = (px == 0u) ? alpha0 : 31u;
    } else if (fmt == 3u) {
        // 16-color
        uint byte_val = read_tex_u8(vram_base + (idx >> 1));
        uint px = ((s & 1) != 0) ? (byte_val >> 4) : (byte_val & 0xFu);
        color = read_pal_u16(pal_base + (px << 1));
        alpha = (px == 0u) ? alpha0 : 31u;
    } else if (fmt == 4u) {
        // 256-color
        uint px = read_tex_u8(vram_base + idx);
        color = read_pal_u16(pal_base + (px << 1));
        alpha = (px == 0u) ? alpha0 : 31u;
    } else if (fmt == 5u) {
        // 4x4 texel compressed (with Slot 1 palette info modes 0..3)
        uint block_off = uint(((t & 0x3FC) << (w_shift - 2u)) + (s & 0x3FC));
        uint vramaddr = (vram_base + block_off + uint(t & 3)) & 0x7FFFFu;
        uint slot1addr = 0x20000u + ((vramaddr & 0x1FFFCu) >> 1);
        if (vramaddr >= 0x40000u) {
            slot1addr += 0x10000u;
        }
        uint val = (vramaddr >= 0x20000u && vramaddr < 0x40000u)
            ? 0u
            : (read_tex_u8(vramaddr) >> (2u * uint(s & 3)));
        uint palinfo = read_tex_u16(slot1addr);
        uint paladdr = pal_base + ((palinfo & 0x3FFFu) << 2);
        uint code = val & 3u;
        uint mode = palinfo >> 14;
        if (code == 0u) {
            color = read_pal_u16(paladdr);
            alpha = 31u;
        } else if (code == 1u) {
            color = read_pal_u16(paladdr + 2u);
            alpha = 31u;
        } else if (code == 2u) {
            if (mode == 1u) {
                uint c0 = read_pal_u16(paladdr);
                uint c1 = read_pal_u16(paladdr + 2u);
                uint r = ((c0 & 0x1Fu) + (c1 & 0x1Fu)) >> 1;
                uint g = (((c0 & 0x3E0u) + (c1 & 0x3E0u)) >> 1) & 0x3E0u;
                uint b = (((c0 & 0x7C00u) + (c1 & 0x7C00u)) >> 1) & 0x7C00u;
                color = r | g | b;
            } else if (mode == 3u) {
                uint c0 = read_pal_u16(paladdr);
                uint c1 = read_pal_u16(paladdr + 2u);
                uint r = ((c0 & 0x1Fu) * 5u + (c1 & 0x1Fu) * 3u) >> 3;
                uint g = (((c0 & 0x3E0u) * 5u + (c1 & 0x3E0u) * 3u) >> 3) & 0x3E0u;
                uint b = (((c0 & 0x7C00u) * 5u + (c1 & 0x7C00u) * 3u) >> 3) & 0x7C00u;
                color = r | g | b;
            } else {
                color = read_pal_u16(paladdr + 4u);
            }
            alpha = 31u;
        } else {
            if (mode == 2u) {
                color = read_pal_u16(paladdr + 6u);
                alpha = 31u;
            } else if (mode == 3u) {
                uint c0 = read_pal_u16(paladdr);
                uint c1 = read_pal_u16(paladdr + 2u);
                uint r = ((c0 & 0x1Fu) * 3u + (c1 & 0x1Fu) * 5u) >> 3;
                uint g = (((c0 & 0x3E0u) * 3u + (c1 & 0x3E0u) * 5u) >> 3) & 0x3E0u;
                uint b = (((c0 & 0x7C00u) * 3u + (c1 & 0x7C00u) * 5u) >> 3) & 0x7C00u;
                color = r | g | b;
                alpha = 31u;
            } else {
                color = 0u;
                alpha = 0u;
            }
        }
    } else if (fmt == 6u) {
        // A5I3
        uint px = read_tex_u8(vram_base + idx);
        color = read_pal_u16(pal_base + ((px & 7u) << 1));
        alpha = px >> 3;
    } else if (fmt == 7u) {
        // Direct 15-bit color
        color = read_tex_u16(vram_base + (idx << 1));
        alpha = ((color & 0x8000u) != 0u) ? 31u : 0u;
    }

    return uvec4(c5to6(color & 0x1Fu), c5to6((color >> 5) & 0x1Fu), c5to6((color >> 10) & 0x1Fu), alpha);
}

// Premultiplied-alpha bilinear sample at floating texel coords -> vec4(r6, g6, b6, a5).
vec4 sample_bilinear(uint texparam, uint texpal_reg, uint fmt, vec2 uv) {
    vec2 p = uv - vec2(0.5);
    ivec2 i0 = ivec2(floor(p));
    vec2 f = p - vec2(i0);

    vec4 t00 = vec4(decode_texel(texparam, texpal_reg, fmt, i0.x,     i0.y));
    vec4 t10 = vec4(decode_texel(texparam, texpal_reg, fmt, i0.x + 1, i0.y));
    vec4 t01 = vec4(decode_texel(texparam, texpal_reg, fmt, i0.x,     i0.y + 1));
    vec4 t11 = vec4(decode_texel(texparam, texpal_reg, fmt, i0.x + 1, i0.y + 1));

    float w00 = (1.0 - f.x) * (1.0 - f.y);
    float w10 = f.x * (1.0 - f.y);
    float w01 = (1.0 - f.x) * f.y;
    float w11 = f.x * f.y;

    float a = t00.a * w00 + t10.a * w10 + t01.a * w01 + t11.a * w11;
    // Weight RGB by texel alpha so transparent pixels do not bleed dark halos.
    float cw00 = w00 * max(t00.a, 0.001);
    float cw10 = w10 * max(t10.a, 0.001);
    float cw01 = w01 * max(t01.a, 0.001);
    float cw11 = w11 * max(t11.a, 0.001);
    float wsum = cw00 + cw10 + cw01 + cw11;
    vec3 rgb = (t00.rgb * cw00 + t10.rgb * cw10 + t01.rgb * cw01 + t11.rgb * cw11) / wsum;
    return vec4(rgb, a);
}

vec4 sample_texture(uint texparam, uint texpal_reg, uint fmt, vec2 uv) {
    if (u.tex_filter == 0u) {
        return vec4(decode_texel(texparam, texpal_reg, fmt, int(floor(uv.x)), int(floor(uv.y))));
    }
    if (u.tex_filter == 1u) {
        return sample_bilinear(texparam, texpal_reg, fmt, uv);
    }

    // In-shader anisotropic filtering along screen-space major axis (4x or 16x).
    vec2 dx = dFdx(uv);
    vec2 dy = dFdy(uv);
    float lx = dot(dx, dx);
    float ly = dot(dy, dy);
    vec2 major = (lx >= ly) ? dx : dy;
    float major_len = sqrt(max(lx, ly));
    float minor_len = sqrt(min(lx, ly));

    float max_aniso = (u.tex_filter == 2u) ? 4.0 : 16.0;
    float ratio = clamp(major_len / max(minor_len, 0.001), 1.0, max_aniso);
    int taps = clamp(int(ceil(ratio)), 1, int(max_aniso));
    if (taps <= 1 || major_len < 0.75) {
        return sample_bilinear(texparam, texpal_reg, fmt, uv);
    }

    vec4 accum = vec4(0.0);
    float wsum = 0.0;
    float inv_taps = 1.0 / float(taps);
    for (int i = 0; i < taps; i++) {
        float offset = ((float(i) + 0.5) * inv_taps - 0.5);
        vec4 s = sample_bilinear(texparam, texpal_reg, fmt, uv + major * offset);
        accum.rgb += s.rgb * max(s.a, 0.001);
        accum.a += s.a;
        wsum += max(s.a, 0.001);
    }
    return vec4(accum.rgb / wsum, accum.a * inv_taps);
}

void main() {
    GpuPolygon poly = poly_buf.polys[vPolyIdx];
    uint poly_id = (poly.attr >> 24) & 0x3Fu;

    // Compute exact DS Z-buffer (linear) or W-buffer (perspective) depth.
    float depth = ((poly.flags & 1u) != 0u) ? vDepthPersp : vDepthLinear;
    if ((poly.flags & 4u) != 0u) {
        // Equal-depth polygon (attr bit 14): tiny bias prevents Z-fighting on coplanar decals.
        depth = max(depth - (256.0 / 16777216.0), 0.0);
    }
    gl_FragDepth = clamp(depth, 0.0, 1.0);

    // Shadow mask volume only updates stencil on depth fail; no shading needed.
    if (pc.pass_mode == 1u) {
        outColor = vec4(0.0);
        outAttr = 0u;
        return;
    }

    // Shadow polygon must not darken the caster that shares its polygon ID.
    if (pc.pass_mode == 2u) {
        uint dst_attr = texelFetch(opaqueAttrTex, ivec2(gl_FragCoord.xy), 0).r;
        if ((dst_attr & 0x3Fu) == poly_id) {
            discard;
        }
    }

    uint blendmode = (poly.attr >> 4) & 3u;
    uint polyalpha = (poly.attr >> 16) & 0x1Fu;
    bool wireframe = (poly.flags & 2u) != 0u;

    vec3 vc = clamp(vColor, 0.0, 63.0);
    if (u.tex_filter == 0u) {
        vc = floor(vc);
    }
    float vr_orig = vc.r;

    if (blendmode == 2u) {
        if ((u.disp_cnt & (1u << 1)) != 0u) {
            // Highlight shading: vertex color becomes grayscale from R, toon added after texture.
            vc = vec3(vc.r);
        } else {
            // Toon shading: look up 32-entry toon table from R >> 1.
            uint tidx = clamp(uint(vc.r) >> 1, 0u, 31u);
            uint toon = read_toon(tidx);
            vc = vec3(
                float(c5to6(toon & 0x1Fu)),
                float(c5to6((toon >> 5) & 0x1Fu)),
                float(c5to6((toon >> 10) & 0x1Fu))
            );
        }
    }

    uint tex_fmt = ((u.disp_cnt & 1u) != 0u) ? ((poly.tex_param >> 26) & 7u) : 0u;
    vec3 rgb;
    float a;

    if (tex_fmt != 0u) {
        vec4 tex = sample_texture(poly.tex_param, poly.tex_palette, tex_fmt, vTexCoord);
        if ((blendmode & 1u) != 0u) {
            // Decal mode (exact DS integer formula when Nearest)
            if (tex.a <= 0.001) {
                rgb = vc;
            } else if (tex.a >= 30.999) {
                rgb = tex.rgb;
            } else {
                rgb = floor((tex.rgb * tex.a + vc * (31.0 - tex.a)) / 32.0);
            }
            a = float(polyalpha);
        } else {
            // Modulate mode: exact DS ((tr + 1) * (vr + 1) - 1) >> 6 and >> 5
            rgb = clamp(floor(((tex.rgb + 1.0) * (vc + 1.0) - 1.0) / 64.0), 0.0, 63.0);
            a = clamp(floor(((tex.a + 1.0) * (float(polyalpha) + 1.0) - 1.0) / 32.0), 0.0, 31.0);
        }
    } else {
        rgb = vc;
        a = float(polyalpha);
    }

    if (blendmode == 2u && (u.disp_cnt & (1u << 1)) != 0u) {
        uint tidx = clamp(uint(vr_orig) >> 1, 0u, 31u);
        uint toon = read_toon(tidx);
        vec3 hl = vec3(
            float(c5to6(toon & 0x1Fu)),
            float(c5to6((toon >> 5) & 0x1Fu)),
            float(c5to6((toon >> 10) & 0x1Fu))
        );
        rgb = min(rgb + hl, vec3(63.0));
    }

    if (wireframe) {
        a = 31.0;
    }

    // Alpha test (DS discards alpha == 0 always, and <= alpha_ref when DISP3DCNT bit 2 is set).
    uint a_int = uint(clamp(floor(a + 0.001), 0.0, 31.0));
    if (a_int == 0u) {
        discard;
    }
    if ((u.disp_cnt & (1u << 2)) != 0u && a_int <= u.alpha_ref) {
        discard;
    }

    // Output 6-bit RGB normalized to 0..1 and 5-bit alpha normalized to 0..1.
    outColor = vec4(clamp(rgb, 0.0, 63.0) / 63.0, float(a_int) / 31.0);

    // Pack attribute: bits 0..5 = poly_id, bit 6 = fog enable, bit 7 = opaque polygon, bit 8 = has color.
    uint fog_bit = ((poly.attr & (1u << 15)) != 0u) ? (1u << 6) : 0u;
    uint opaque_bit = (pc.pass_mode == 0u) ? (1u << 7) : 0u;
    outAttr = poly_id | fog_bit | opaque_bit | (1u << 8);
}
