// Nintendo DS hardware 3D + layered 2D/3D GPU renderer plugin for emuforge WASM (`DS3D`, GPL-3.0-or-later).
// Implements both WebGPU (primary, WGSL) and WebGL2 (fallback, GLSL ES 3.00) pipelines mirroring
// `dsemu-vulkan`: upscaled 3D (1x..8x), all 7 DS texture formats (including 4x4 compressed),
// Nearest / Bilinear / Anisotropic 4x & 16x filtering, Z/W depth, shadow volumes, translucent
// polygon-ID stencil rules, 8-color edge marking, 32-entry depth fog, layered 2D+3D compositing
// with hi-res DISPCAPCNT capture substitution, all 6 dual-screen layouts, 4 rotations, gap, and FXAA.

export const DS3D_HEADER_BYTES = 144;
export const DS3D_UNIFORMS_BYTES = 352;
export const DS3D_BATCH_BYTES = 16;
export const DS3D_POLYGON_BYTES = 16;
export const DS3D_VERTEX_BYTES = 32;
export const DS3D_SCANLINE_BYTES = 32;
export const DS_WIDTH = 256;
export const DS_HEIGHT = 192;
export const DS_PIXELS = DS_WIDTH * DS_HEIGHT;
export const TEX_VRAM_BYTES = 512 * 1024;
export const TEX_PAL_BYTES = 128 * 1024;

export const FLAG_HAS_3D = 1 << 0;
export const FLAG_HAS_2D = 1 << 1;
export const FLAG_CLEAR_ZERO_ALPHA = 1 << 2;
export const FLAG_FXAA = 1 << 3;
export const FLAG_RESET_CAPTURES = 1 << 4;

const BATCH_OPAQUE = 0;
const BATCH_SHADOW_MASK = 1;
const BATCH_SHADOW_POLY = 2;
const BATCH_TRANSLUCENT = 3;

/**
 * Parses a `"DS3D"` binary frame packet into zero-copy views over the underlying ArrayBuffer.
 */
export function parseDs3dPacket(bytes) {
  const src = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  if (src.byteLength < DS3D_HEADER_BYTES) {
    throw new Error(`DS3D packet too short (${src.byteLength} bytes)`);
  }
  const view = new DataView(src.buffer, src.byteOffset, src.byteLength);
  const magic = String.fromCharCode(
    view.getUint8(0),
    view.getUint8(1),
    view.getUint8(2),
    view.getUint8(3),
  );
  if (magic !== "DS3D") {
    throw new Error(`unexpected packet magic "${magic}" (expected "DS3D")`);
  }
  const version = view.getUint32(4, true);
  const flags = view.getUint32(8, true);
  const scale = Math.max(1, Math.min(8, view.getUint32(12, true)));
  const texFilter = view.getUint32(16, true);
  const clearStencil = view.getUint32(20, true) & 0xff;
  const validCaptureMask = view.getUint32(24, true);
  const captureDstBank = view.getUint32(28, true);
  const captureFlags = view.getUint32(32, true);
  const outW = Math.max(1, view.getUint32(36, true));
  const outH = Math.max(1, view.getUint32(40, true));
  const rotation = view.getUint32(44, true) & 3;
  const numRects = Math.min(3, view.getUint32(48, true));
  const screensPacked = view.getUint32(52, true);
  const vertCount = view.getUint32(56, true);
  const indexCount = view.getUint32(60, true);
  const polyCount = view.getUint32(64, true);
  const opaqueBatchCount = view.getUint32(68, true);
  const pass2BatchCount = view.getUint32(72, true);
  const texSpanCount = view.getUint32(76, true);
  const palSpanCount = view.getUint32(80, true);

  const rects = [
    [view.getInt32(88, true), view.getInt32(92, true), view.getInt32(96, true), view.getInt32(100, true)],
    [view.getInt32(104, true), view.getInt32(108, true), view.getInt32(112, true), view.getInt32(116, true)],
    [view.getInt32(120, true), view.getInt32(124, true), view.getInt32(128, true), view.getInt32(132, true)],
  ];
  const screens = [
    screensPacked & 0xff,
    (screensPacked >>> 8) & 0xff,
    (screensPacked >>> 16) & 0xff,
    0,
  ];

  const has3d = (flags & FLAG_HAS_3D) !== 0;
  const has2d = (flags & FLAG_HAS_2D) !== 0;
  let off = DS3D_HEADER_BYTES;

  let uniforms3d = null;
  let dispCnt3d = 0;
  const texSpans = [];
  const palSpans = [];
  let opaqueBatches = null;
  let pass2Batches = null;
  let polygons = null;
  let vertices = null;
  let indices = null;

  if (has3d) {
    uniforms3d = src.subarray(off, off + DS3D_UNIFORMS_BYTES);
    dispCnt3d = view.getUint32(off, true);
    off += DS3D_UNIFORMS_BYTES;

    for (let i = 0; i < texSpanCount; i++) {
      const byteOff = view.getUint32(off, true);
      const byteLen = view.getUint32(off + 4, true);
      off += 8;
      texSpans.push({ offset: byteOff, bytes: src.subarray(off, off + byteLen) });
      off += byteLen;
    }
    for (let i = 0; i < palSpanCount; i++) {
      const byteOff = view.getUint32(off, true);
      const byteLen = view.getUint32(off + 4, true);
      off += 8;
      palSpans.push({ offset: byteOff, bytes: src.subarray(off, off + byteLen) });
      off += byteLen;
    }

    opaqueBatches = new Uint32Array(src.buffer, src.byteOffset + off, opaqueBatchCount * 4);
    off += opaqueBatchCount * DS3D_BATCH_BYTES;

    pass2Batches = new Uint32Array(src.buffer, src.byteOffset + off, pass2BatchCount * 4);
    off += pass2BatchCount * DS3D_BATCH_BYTES;

    polygons = src.subarray(off, off + polyCount * DS3D_POLYGON_BYTES);
    off += polyCount * DS3D_POLYGON_BYTES;

    vertices = src.subarray(off, off + vertCount * DS3D_VERTEX_BYTES);
    off += vertCount * DS3D_VERTEX_BYTES;

    indices = src.subarray(off, off + indexCount * 4);
    off += indexCount * 4;
  }

  let scanlines = null;
  let engANo3d = null;
  let engA3dInfo = null;
  let engB = null;
  if (has2d) {
    const scanBytes = DS_HEIGHT * DS3D_SCANLINE_BYTES;
    scanlines = src.subarray(off, off + scanBytes);
    off += scanBytes;

    const layerBytes = DS_PIXELS * 4;
    engANo3d = src.subarray(off, off + layerBytes);
    off += layerBytes;
    engA3dInfo = src.subarray(off, off + layerBytes);
    off += layerBytes;
    engB = src.subarray(off, off + layerBytes);
    off += layerBytes;
  }

  return {
    magic,
    version,
    flags,
    has3d,
    has2d,
    clearHasZeroAlpha: (flags & FLAG_CLEAR_ZERO_ALPHA) !== 0,
    fxaa: (flags & FLAG_FXAA) !== 0,
    resetCaptures: (flags & FLAG_RESET_CAPTURES) !== 0,
    scale,
    texFilter,
    clearStencil,
    validCaptureMask,
    captureDstBank,
    captureFlags,
    outW,
    outH,
    rotation,
    numRects,
    rects,
    screens,
    vertCount,
    indexCount,
    polyCount,
    opaqueBatchCount,
    pass2BatchCount,
    uniforms3d,
    dispCnt3d,
    texSpans,
    palSpans,
    opaqueBatches,
    pass2Batches,
    polygons,
    vertices,
    indices,
    scanlines,
    engANo3d,
    engA3dInfo,
    engB,
  };
}

function nextPow2(n) {
  let v = Math.max(64, n | 0);
  v--;
  v |= v >> 1;
  v |= v >> 2;
  v |= v >> 4;
  v |= v >> 8;
  v |= v >> 16;
  return v + 1;
}

// ---------------------------------------------------------------------------
// WebGPU WGSL Shaders for DS3D
// ---------------------------------------------------------------------------

const WGSL_UNIFORMS_3D_STRUCT = /* wgsl */ `
struct Uniforms3d {
  disp_cnt: u32,
  clear_attr1: u32,
  clear_attr2: u32,
  alpha_ref: u32,
  fog_color: u32,
  fog_offset: u32,
  fog_shift: u32,
  scale: u32,
  tex_filter: u32,
  pass_flags: u32,
  pad0: u32,
  pad1: u32,
  toon_table: array<vec4<u32>, 8>,
  edge_table: array<vec4<u32>, 2>,
  fog_table: array<vec4<u32>, 9>,
};

fn c5to6(c: u32) -> u32 {
  return select((c << 1u) | 1u, 0u, c == 0u);
}

fn read_vec4_u32(v: vec4<u32>, lane: u32) -> u32 {
  if (lane == 0u) { return v.x; }
  if (lane == 1u) { return v.y; }
  if (lane == 2u) { return v.z; }
  return v.w;
}
`;

const WGSL_CLEAR_3D = /* wgsl */ `
${WGSL_UNIFORMS_3D_STRUCT}

@group(0) @binding(0) var<uniform> u: Uniforms3d;
@group(0) @binding(1) var<storage, read> tex_vram: array<u32>;

struct VsOut {
  @builtin(position) pos: vec4<f32>,
  @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
  let x = f32(i32(vid & 1u) * 4 - 1);
  let y = f32(1 - i32(vid & 2u) * 2);
  var out: VsOut;
  out.pos = vec4<f32>(x, y, 0.0, 1.0);
  out.uv = vec2<f32>((x + 1.0) * 0.5, (1.0 - y) * 0.5);
  return out;
}

fn read_tex_u16(byte_addr: u32) -> u32 {
  let word = tex_vram[(byte_addr & 0x7FFFEu) >> 2u];
  return select(word & 0xFFFFu, word >> 16u, (byte_addr & 2u) != 0u);
}

struct FsOut {
  @location(0) color: vec4<f32>,
  @location(1) attr: u32,
  @builtin(frag_depth) depth: f32,
};

@fragment
fn fs_main(in: VsOut) -> FsOut {
  let poly_id = (u.clear_attr1 >> 24u) & 0x3Fu;
  var out: FsOut;
  if ((u.disp_cnt & (1u << 14u)) != 0u) {
    let px = clamp(u32(in.uv.x * 256.0), 0u, 255u);
    let py = clamp(u32(in.uv.y * 192.0), 0u, 191u);
    let xoff = (((u.clear_attr2 >> 16u) & 0xFFu) + px) & 0xFFu;
    let yoff = (((u.clear_attr2 >> 24u) & 0xFFu) + py) & 0xFFu;
    let off = (yoff << 9u) + (xoff << 1u);

    let val2 = read_tex_u16(0x40000u + off);
    let val3 = read_tex_u16(0x60000u + off);

    let r6 = c5to6(val2 & 0x1Fu);
    let g6 = c5to6((val2 >> 5u) & 0x1Fu);
    let b6 = c5to6((val2 >> 10u) & 0x1Fu);
    let a5 = select(0u, 31u, (val2 & 0x8000u) != 0u);
    let z24 = ((val3 & 0x7FFFu) * 0x200u) + 0x1FFu;
    let fog_bit = select(0u, 1u << 6u, (val3 & 0x8000u) != 0u);

    out.color = vec4<f32>(f32(r6) / 63.0, f32(g6) / 63.0, f32(b6) / 63.0, f32(a5) / 31.0);
    out.attr = poly_id | fog_bit | select(0u, 1u << 8u, a5 > 0u);
    out.depth = f32(z24) / 16777216.0;
  } else {
    let r6 = c5to6(u.clear_attr1 & 0x1Fu);
    let g6 = c5to6((u.clear_attr1 >> 5u) & 0x1Fu);
    let b6 = c5to6((u.clear_attr1 >> 10u) & 0x1Fu);
    let a5 = (u.clear_attr1 >> 16u) & 0x1Fu;
    let z24 = ((u.clear_attr2 & 0x7FFFu) * 0x200u) + 0x1FFu;
    let fog_bit = select(0u, 1u << 6u, (u.clear_attr1 & 0x8000u) != 0u);

    out.color = vec4<f32>(f32(r6) / 63.0, f32(g6) / 63.0, f32(b6) / 63.0, f32(a5) / 31.0);
    out.attr = poly_id | fog_bit | select(0u, 1u << 8u, a5 > 0u);
    out.depth = f32(z24) / 16777216.0;
  }
  return out;
}

@fragment
fn fs_shadow_clear() -> @location(0) vec4<f32> {
  return vec4<f32>(0.0);
}
`;

const WGSL_POLY_3D = /* wgsl */ `
${WGSL_UNIFORMS_3D_STRUCT}

struct PassUniform {
  pass_mode: u32,
  alpha_blend: u32,
  _p0: u32,
  _p1: u32,
};

struct GpuPolygon {
  attr: u32,
  tex_param: u32,
  tex_palette: u32,
  flags: u32,
};

@group(0) @binding(0) var<uniform> u: Uniforms3d;
@group(0) @binding(1) var<storage, read> tex_vram: array<u32>;
@group(0) @binding(2) var<storage, read> tex_pal: array<u32>;
@group(0) @binding(3) var<storage, read> poly_buf: array<GpuPolygon>;
@group(0) @binding(4) var opaqueAttrTex: texture_2d<u32>;
@group(0) @binding(5) var<uniform> pc: PassUniform;

struct VsIn {
  @location(0) pos_hires: vec2<i32>,
  @location(1) depth_24: i32,
  @location(2) w_clip: f32,
  @location(3) color_poly: vec4<u32>,
  @location(4) tex_coords: vec2<i32>,
};

struct VsOut {
  @builtin(position) clip: vec4<f32>,
  @location(0) color: vec3<f32>,
  @location(1) tex_coord: vec2<f32>,
  @location(2) depth_persp: f32,
  @location(3) @interpolate(linear) depth_linear: f32,
  @location(4) @interpolate(flat) poly_idx: u32,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
  let ndc_x = (f32(in.pos_hires.x) / (256.0 * 16.0)) * 2.0 - 1.0;
  let ndc_y = 1.0 - (f32(in.pos_hires.y) / (192.0 * 16.0)) * 2.0;
  let depth_norm = clamp(f32(in.depth_24) / 16777216.0, 0.0, 1.0);
  let w = max(in.w_clip, 1.0);

  var out: VsOut;
  out.clip = vec4<f32>(ndc_x * w, ndc_y * w, depth_norm * w, w);
  out.color = vec3<f32>(in.color_poly.rgb) / 8.0;
  out.tex_coord = vec2<f32>(in.tex_coords) / 16.0;
  out.depth_persp = depth_norm;
  out.depth_linear = depth_norm;
  out.poly_idx = in.color_poly.w;
  return out;
}

fn read_tex_u8(byte_addr: u32) -> u32 {
  let a = byte_addr & 0x7FFFFu;
  let word = tex_vram[a >> 2u];
  return (word >> ((a & 3u) * 8u)) & 0xFFu;
}

fn read_tex_u16(byte_addr: u32) -> u32 {
  let a = byte_addr & 0x7FFFEu;
  let word = tex_vram[a >> 2u];
  return select(word & 0xFFFFu, word >> 16u, (a & 2u) != 0u);
}

fn read_pal_u16(byte_addr: u32) -> u32 {
  let a = byte_addr & 0x1FFFEu;
  let word = tex_pal[a >> 2u];
  return select(word & 0xFFFFu, word >> 16u, (a & 2u) != 0u);
}

fn read_toon(idx: u32) -> u32 {
  return read_vec4_u32(u.toon_table[idx >> 2u], idx & 3u);
}

fn wrap_coord(c: i32, size: i32, mask: i32, rep: bool, flip: bool) -> i32 {
  if (rep) {
    if (flip && ((c & size) != 0)) {
      return mask - (c & mask);
    }
    return c & mask;
  }
  return clamp(c, 0, mask);
}

fn decode_texel(texparam: u32, texpal_reg: u32, fmt: u32, s_in: i32, t_in: i32) -> vec4<u32> {
  let w_shift = 3u + ((texparam >> 20u) & 7u);
  let w = 1 << w_shift;
  let h = 8 << ((texparam >> 23u) & 7u);
  let s = wrap_coord(s_in, w, w - 1, (texparam & (1u << 16u)) != 0u, (texparam & (1u << 18u)) != 0u);
  let t = wrap_coord(t_in, h, h - 1, (texparam & (1u << 17u)) != 0u, (texparam & (1u << 19u)) != 0u);

  let vram_base = (texparam & 0xFFFFu) << 3u;
  let pal_base = select(texpal_reg << 4u, texpal_reg << 3u, fmt == 2u);
  let alpha0 = select(31u, 0u, (texparam & (1u << 29u)) != 0u);
  let idx = u32((t << w_shift) + s);

  var color = 0u;
  var alpha = 0u;

  if (fmt == 1u) {
    let px = read_tex_u8(vram_base + idx);
    color = read_pal_u16(pal_base + ((px & 0x1Fu) << 1u));
    alpha = ((px >> 3u) & 0x1Cu) + (px >> 6u);
  } else if (fmt == 2u) {
    let px = (read_tex_u8(vram_base + (idx >> 2u)) >> ((u32(s) & 3u) << 1u)) & 3u;
    color = read_pal_u16(pal_base + (px << 1u));
    alpha = select(31u, alpha0, px == 0u);
  } else if (fmt == 3u) {
    let byte_val = read_tex_u8(vram_base + (idx >> 1u));
    let px = select(byte_val & 0xFu, byte_val >> 4u, (s & 1) != 0);
    color = read_pal_u16(pal_base + (px << 1u));
    alpha = select(31u, alpha0, px == 0u);
  } else if (fmt == 4u) {
    let px = read_tex_u8(vram_base + idx);
    color = read_pal_u16(pal_base + (px << 1u));
    alpha = select(31u, alpha0, px == 0u);
  } else if (fmt == 5u) {
    let block_off = u32(((t & 0x3FC) << (w_shift - 2u)) + (s & 0x3FC));
    let vramaddr = (vram_base + block_off + u32(t & 3)) & 0x7FFFFu;
    var slot1addr = 0x20000u + ((vramaddr & 0x1FFFCu) >> 1u);
    if (vramaddr >= 0x40000u) {
      slot1addr += 0x10000u;
    }
    let val = select(read_tex_u8(vramaddr) >> (2u * u32(s & 3)), 0u, vramaddr >= 0x20000u && vramaddr < 0x40000u);
    let palinfo = read_tex_u16(slot1addr);
    let paladdr = pal_base + ((palinfo & 0x3FFFu) << 2u);
    let code = val & 3u;
    let mode = palinfo >> 14u;
    if (code == 0u) {
      color = read_pal_u16(paladdr);
      alpha = 31u;
    } else if (code == 1u) {
      color = read_pal_u16(paladdr + 2u);
      alpha = 31u;
    } else if (code == 2u) {
      if (mode == 1u) {
        let c0 = read_pal_u16(paladdr);
        let c1 = read_pal_u16(paladdr + 2u);
        let r = ((c0 & 0x1Fu) + (c1 & 0x1Fu)) >> 1u;
        let g = (((c0 & 0x3E0u) + (c1 & 0x3E0u)) >> 1u) & 0x3E0u;
        let b = (((c0 & 0x7C00u) + (c1 & 0x7C00u)) >> 1u) & 0x7C00u;
        color = r | g | b;
      } else if (mode == 3u) {
        let c0 = read_pal_u16(paladdr);
        let c1 = read_pal_u16(paladdr + 2u);
        let r = ((c0 & 0x1Fu) * 5u + (c1 & 0x1Fu) * 3u) >> 3u;
        let g = (((c0 & 0x3E0u) * 5u + (c1 & 0x3E0u) * 3u) >> 3u) & 0x3E0u;
        let b = (((c0 & 0x7C00u) * 5u + (c1 & 0x7C00u) * 3u) >> 3u) & 0x7C00u;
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
        let c0 = read_pal_u16(paladdr);
        let c1 = read_pal_u16(paladdr + 2u);
        let r = ((c0 & 0x1Fu) * 3u + (c1 & 0x1Fu) * 5u) >> 3u;
        let g = (((c0 & 0x3E0u) * 3u + (c1 & 0x3E0u) * 5u) >> 3u) & 0x3E0u;
        let b = (((c0 & 0x7C00u) * 3u + (c1 & 0x7C00u) * 5u) >> 3u) & 0x7C00u;
        color = r | g | b;
        alpha = 31u;
      } else {
        color = 0u;
        alpha = 0u;
      }
    }
  } else if (fmt == 6u) {
    let px = read_tex_u8(vram_base + idx);
    color = read_pal_u16(pal_base + ((px & 7u) << 1u));
    alpha = px >> 3u;
  } else if (fmt == 7u) {
    color = read_tex_u16(vram_base + (idx << 1u));
    alpha = select(0u, 31u, (color & 0x8000u) != 0u);
  }

  return vec4<u32>(c5to6(color & 0x1Fu), c5to6((color >> 5u) & 0x1Fu), c5to6((color >> 10u) & 0x1Fu), alpha);
}

fn sample_bilinear(texparam: u32, texpal_reg: u32, fmt: u32, uv: vec2<f32>) -> vec4<f32> {
  let p = uv - vec2<f32>(0.5);
  let i0 = vec2<i32>(floor(p));
  let f = p - vec2<f32>(i0);

  let t00 = vec4<f32>(decode_texel(texparam, texpal_reg, fmt, i0.x,     i0.y));
  let t10 = vec4<f32>(decode_texel(texparam, texpal_reg, fmt, i0.x + 1, i0.y));
  let t01 = vec4<f32>(decode_texel(texparam, texpal_reg, fmt, i0.x,     i0.y + 1));
  let t11 = vec4<f32>(decode_texel(texparam, texpal_reg, fmt, i0.x + 1, i0.y + 1));

  let w00 = (1.0 - f.x) * (1.0 - f.y);
  let w10 = f.x * (1.0 - f.y);
  let w01 = (1.0 - f.x) * f.y;
  let w11 = f.x * f.y;

  let a = t00.a * w00 + t10.a * w10 + t01.a * w01 + t11.a * w11;
  let cw00 = w00 * max(t00.a, 0.001);
  let cw10 = w10 * max(t10.a, 0.001);
  let cw01 = w01 * max(t01.a, 0.001);
  let cw11 = w11 * max(t11.a, 0.001);
  let wsum = cw00 + cw10 + cw01 + cw11;
  let rgb = (t00.rgb * cw00 + t10.rgb * cw10 + t01.rgb * cw01 + t11.rgb * cw11) / wsum;
  return vec4<f32>(rgb, a);
}

fn sample_texture(texparam: u32, texpal_reg: u32, fmt: u32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
  if (u.tex_filter == 0u) {
    return vec4<f32>(decode_texel(texparam, texpal_reg, fmt, i32(floor(uv.x)), i32(floor(uv.y))));
  }
  if (u.tex_filter == 1u) {
    return sample_bilinear(texparam, texpal_reg, fmt, uv);
  }
  let lx = dot(dx, dx);
  let ly = dot(dy, dy);
  let major = select(dy, dx, lx >= ly);
  let major_len = sqrt(max(lx, ly));
  let minor_len = sqrt(min(lx, ly));

  let max_aniso = select(16.0, 4.0, u.tex_filter == 2u);
  let ratio = clamp(major_len / max(minor_len, 0.001), 1.0, max_aniso);
  let taps = clamp(i32(ceil(ratio)), 1, i32(max_aniso));
  if (taps <= 1 || major_len < 0.75) {
    return sample_bilinear(texparam, texpal_reg, fmt, uv);
  }

  var accum = vec4<f32>(0.0);
  var wsum = 0.0;
  let inv_taps = 1.0 / f32(taps);
  for (var i = 0; i < taps; i++) {
    let offset = (f32(i) + 0.5) * inv_taps - 0.5;
    let s = sample_bilinear(texparam, texpal_reg, fmt, uv + major * offset);
    let w = max(s.a, 0.001);
    accum = vec4<f32>(accum.rgb + s.rgb * w, accum.a + s.a);
    wsum += w;
  }
  return vec4<f32>(accum.rgb / wsum, accum.a * inv_taps);
}

struct ShadeResult {
  color: vec4<f32>,
  attr: u32,
  depth: f32,
  discarded: bool,
};

fn shade_common(in: VsOut) -> ShadeResult {
  let duv_dx = dpdx(in.tex_coord);
  let duv_dy = dpdy(in.tex_coord);

  let poly = poly_buf[in.poly_idx];
  let poly_id = (poly.attr >> 24u) & 0x3Fu;

  var depth = select(in.depth_linear, in.depth_persp, (poly.flags & 1u) != 0u);
  if ((poly.flags & 4u) != 0u) {
    depth = max(depth - (256.0 / 16777216.0), 0.0);
  }
  depth = clamp(depth, 0.0, 1.0);

  if (pc.pass_mode == 1u) {
    return ShadeResult(vec4<f32>(0.0), 0u, depth, false);
  }

  if (pc.pass_mode == 2u) {
    let dst_attr = textureLoad(opaqueAttrTex, vec2<i32>(i32(in.clip.x), i32(in.clip.y)), 0).r;
    if ((dst_attr & 0x3Fu) == poly_id) {
      return ShadeResult(vec4<f32>(0.0), 0u, depth, true);
    }
  }

  let blendmode = (poly.attr >> 4u) & 3u;
  let polyalpha = (poly.attr >> 16u) & 0x1Fu;
  let wireframe = (poly.flags & 2u) != 0u;

  var vc = clamp(in.color, vec3<f32>(0.0), vec3<f32>(63.0));
  if (u.tex_filter == 0u) {
    vc = floor(vc);
  }
  let vr_orig = vc.r;

  if (blendmode == 2u) {
    if ((u.disp_cnt & (1u << 1u)) != 0u) {
      vc = vec3<f32>(vc.r);
    } else {
      let tidx = clamp(u32(vc.r) >> 1u, 0u, 31u);
      let toon = read_toon(tidx);
      vc = vec3<f32>(
        f32(c5to6(toon & 0x1Fu)),
        f32(c5to6((toon >> 5u) & 0x1Fu)),
        f32(c5to6((toon >> 10u) & 0x1Fu)),
      );
    }
  }

  let tex_fmt = select(0u, (poly.tex_param >> 26u) & 7u, (u.disp_cnt & 1u) != 0u);
  var rgb: vec3<f32>;
  var a: f32;

  if (tex_fmt != 0u) {
    let tex = sample_texture(poly.tex_param, poly.tex_palette, tex_fmt, in.tex_coord, duv_dx, duv_dy);
    if ((blendmode & 1u) != 0u) {
      if (tex.a <= 0.001) {
        rgb = vc;
      } else if (tex.a >= 30.999) {
        rgb = tex.rgb;
      } else {
        rgb = floor((tex.rgb * tex.a + vc * (31.0 - tex.a)) / 32.0);
      }
      a = f32(polyalpha);
    } else {
      rgb = clamp(floor(((tex.rgb + vec3<f32>(1.0)) * (vc + vec3<f32>(1.0)) - vec3<f32>(1.0)) / 64.0), vec3<f32>(0.0), vec3<f32>(63.0));
      a = clamp(floor(((tex.a + 1.0) * (f32(polyalpha) + 1.0) - 1.0) / 32.0), 0.0, 31.0);
    }
  } else {
    rgb = vc;
    a = f32(polyalpha);
  }

  if (blendmode == 2u && (u.disp_cnt & (1u << 1u)) != 0u) {
    let tidx = clamp(u32(vr_orig) >> 1u, 0u, 31u);
    let toon = read_toon(tidx);
    let hl = vec3<f32>(
      f32(c5to6(toon & 0x1Fu)),
      f32(c5to6((toon >> 5u) & 0x1Fu)),
      f32(c5to6((toon >> 10u) & 0x1Fu)),
    );
    rgb = min(rgb + hl, vec3<f32>(63.0));
  }

  if (wireframe) {
    a = 31.0;
  }

  let a_int = u32(clamp(floor(a + 0.001), 0.0, 31.0));
  if (a_int == 0u || ((u.disp_cnt & (1u << 2u)) != 0u && a_int <= u.alpha_ref)) {
    return ShadeResult(vec4<f32>(0.0), 0u, depth, true);
  }

  let fog_bit = select(0u, 1u << 6u, (poly.attr & (1u << 15u)) != 0u);
  let opaque_bit = select(0u, 1u << 7u, pc.pass_mode == 0u);
  let attr = poly_id | fog_bit | opaque_bit | (1u << 8u);
  return ShadeResult(vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(63.0)) / 63.0, f32(a_int) / 31.0), attr, depth, false);
}

struct FsPass1Out {
  @location(0) color: vec4<f32>,
  @location(1) attr: u32,
  @builtin(frag_depth) depth: f32,
};

@fragment
fn fs_pass1(in: VsOut) -> FsPass1Out {
  let r = shade_common(in);
  if (r.discarded) { discard; }
  return FsPass1Out(r.color, r.attr, r.depth);
}

struct FsPass2Out {
  @location(0) color: vec4<f32>,
  @builtin(frag_depth) depth: f32,
};

@fragment
fn fs_pass2(in: VsOut) -> FsPass2Out {
  let r = shade_common(in);
  if (r.discarded) { discard; }
  return FsPass2Out(r.color, r.depth);
}
`;

const WGSL_POST_3D = /* wgsl */ `
${WGSL_UNIFORMS_3D_STRUCT}

@group(0) @binding(0) var<uniform> u: Uniforms3d;
@group(0) @binding(1) var colorTex: texture_2d<f32>;
@group(0) @binding(2) var attrTex: texture_2d<u32>;
@group(0) @binding(3) var depthTex: texture_depth_2d;

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
  let x = f32(i32(vid & 1u) * 4 - 1);
  let y = f32(1 - i32(vid & 2u) * 2);
  return vec4<f32>(x, y, 0.0, 1.0);
}

fn read_edge(idx: u32) -> u32 {
  return read_vec4_u32(u.edge_table[idx >> 2u], idx & 3u);
}

fn read_fog(idx: u32) -> u32 {
  return read_vec4_u32(u.fog_table[idx >> 2u], idx & 3u);
}

@fragment
fn fs_main(@builtin(position) fc: vec4<f32>) -> @location(0) vec4<f32> {
  let coord = vec2<i32>(i32(fc.x), i32(fc.y));
  let dims = vec2<i32>(textureDimensions(colorTex, 0));

  var col = textureLoad(colorTex, coord, 0);
  let attr = textureLoad(attrTex, coord, 0).r;
  let depth_f = textureLoad(depthTex, coord, 0);

  if ((u.disp_cnt & (1u << 5u)) != 0u && (attr & (1u << 7u)) != 0u) {
    let poly_id = attr & 0x3Fu;
    let step_px = i32(max(u.scale, 1u));
    let c_l = clamp(coord + vec2<i32>(-step_px, 0), vec2<i32>(0), dims - vec2<i32>(1));
    let c_r = clamp(coord + vec2<i32>( step_px, 0), vec2<i32>(0), dims - vec2<i32>(1));
    let c_u = clamp(coord + vec2<i32>(0, -step_px), vec2<i32>(0), dims - vec2<i32>(1));
    let c_d = clamp(coord + vec2<i32>(0,  step_px), vec2<i32>(0), dims - vec2<i32>(1));

    var is_edge = false;
    if ((textureLoad(attrTex, c_l, 0).r & 0x3Fu) != poly_id && depth_f < textureLoad(depthTex, c_l, 0)) { is_edge = true; }
    if ((textureLoad(attrTex, c_r, 0).r & 0x3Fu) != poly_id && depth_f < textureLoad(depthTex, c_r, 0)) { is_edge = true; }
    if ((textureLoad(attrTex, c_u, 0).r & 0x3Fu) != poly_id && depth_f < textureLoad(depthTex, c_u, 0)) { is_edge = true; }
    if ((textureLoad(attrTex, c_d, 0).r & 0x3Fu) != poly_id && depth_f < textureLoad(depthTex, c_d, 0)) { is_edge = true; }

    if (is_edge) {
      let ec = read_edge(poly_id >> 3u);
      col = vec4<f32>(
        vec3<f32>(
          f32(c5to6(ec & 0x1Fu)),
          f32(c5to6((ec >> 5u) & 0x1Fu)),
          f32(c5to6((ec >> 10u) & 0x1Fu)),
        ) / 63.0,
        col.a,
      );
    }
  }

  if ((u.disp_cnt & (1u << 7u)) != 0u && (attr & (1u << 6u)) != 0u) {
    let z = u32(clamp(depth_f * 16777216.0, 0.0, 16777215.0));
    var density_id = 0u;
    var density_frac = 0u;
    if (z >= u.fog_offset) {
      let dz = ((z - u.fog_offset) >> 2u) << u.fog_shift;
      let id = dz >> 17u;
      if (id >= 32u) {
        density_id = 32u;
        density_frac = 0u;
      } else {
        density_id = id;
        density_frac = dz & 0x1FFFFu;
      }
    }
    let d0 = read_fog(density_id);
    let d1 = read_fog(density_id + 1u);
    var density = (d0 * (0x20000u - density_frac) + d1 * density_frac) >> 17u;
    if (density >= 127u) {
      density = 128u;
    }
    let f = f32(density) / 128.0;

    let fog_rgb = vec3<f32>(
      f32(c5to6(u.fog_color & 0x1Fu)),
      f32(c5to6((u.fog_color >> 5u) & 0x1Fu)),
      f32(c5to6((u.fog_color >> 10u) & 0x1Fu)),
    ) / 63.0;
    let fog_a = f32((u.fog_color >> 16u) & 0x1Fu) / 31.0;

    if ((u.disp_cnt & (1u << 6u)) == 0u) {
      col = vec4<f32>(mix(col.rgb, fog_rgb, f), col.a);
    }
    col.a = mix(col.a, fog_a, f);
  }

  return col;
}
`;

const WGSL_COMPOSITE_2D = /* wgsl */ `
struct CompositeUniform {
  scale: u32,
  valid_capture_mask: u32,
  capture_dst_bank: u32,
  capture_flags: u32,
};

struct ScanlineMeta {
  bg0_hofs: i32,
  blend_cnt: u32,
  eva_evb_evy: u32,
  master_bright_a: u32,
  master_bright_b: u32,
  disp_flags: u32,
  cap_b_offset: u32,
  reserved: u32,
};

@group(0) @binding(0) var<uniform> pc: CompositeUniform;
@group(0) @binding(1) var<storage, read> eng_a_no3d: array<u32>;
@group(0) @binding(2) var<storage, read> eng_a_3d_info: array<u32>;
@group(0) @binding(3) var<storage, read> eng_b: array<u32>;
@group(0) @binding(4) var<storage, read> scanlines: array<ScanlineMeta>;
@group(0) @binding(5) var post3dTex: texture_2d<f32>;
@group(0) @binding(6) var cap0Tex: texture_2d<f32>;
@group(0) @binding(7) var cap1Tex: texture_2d<f32>;
@group(0) @binding(8) var cap2Tex: texture_2d<f32>;
@group(0) @binding(9) var cap3Tex: texture_2d<f32>;
@group(0) @binding(10) var topScreenImg: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(11) var botScreenImg: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(12) var captureOutImg: texture_storage_2d<rgba8unorm, write>;

fn unpack_rgb18(v: u32) -> vec3<u32> {
  return vec3<u32>(v & 0x3Fu, (v >> 8u) & 0x3Fu, (v >> 16u) & 0x3Fu);
}

fn color_blend4(c1: vec3<u32>, c2: vec3<u32>, eva: u32, evb: u32) -> vec3<u32> {
  return min((c1 * eva + c2 * evb + vec3<u32>(8u)) >> vec3<u32>(4u), vec3<u32>(63u));
}

fn color_blend5(c1: vec3<u32>, c2: vec3<u32>, a5: u32) -> vec3<u32> {
  let eva = a5 + 1u;
  if (eva >= 32u) { return c1; }
  let evb = 32u - eva;
  return min((c1 * eva + c2 * evb + vec3<u32>(16u)) >> vec3<u32>(5u), vec3<u32>(63u));
}

fn color_bright_up(c: vec3<u32>, factor: u32, bias: u32) -> vec3<u32> {
  return c + (((vec3<u32>(63u) - c) * factor + vec3<u32>(bias)) >> vec3<u32>(4u));
}

fn color_bright_down(c: vec3<u32>, factor: u32, bias: u32) -> vec3<u32> {
  return c - ((c * factor + vec3<u32>(bias)) >> vec3<u32>(4u));
}

fn apply_master_brightness(regval: u32, c: vec3<u32>) -> vec3<u32> {
  let mode = regval >> 14u;
  let factor = min(regval & 0x1Fu, 16u);
  if (factor == 0u) { return c; }
  if (mode == 1u) { return color_bright_up(c, factor, 0u); }
  if (mode == 2u) { return color_bright_down(c, factor, 15u); }
  return c;
}

fn rgb18_to_rgba8(c6: vec3<u32>) -> vec4<f32> {
  let c8 = (c6 << vec3<u32>(2u)) | (c6 >> vec3<u32>(4u));
  return vec4<f32>(vec3<f32>(c8) / 255.0, 1.0);
}

fn fetch_capture(bank: u32, p: vec2<i32>) -> vec4<f32> {
  if (bank == 0u) { return textureLoad(cap0Tex, p, 0); }
  if (bank == 1u) { return textureLoad(cap1Tex, p, 0); }
  if (bank == 2u) { return textureLoad(cap2Tex, p, 0); }
  return textureLoad(cap3Tex, p, 0);
}

@compute @workgroup_size(16, 16, 1)
fn cs_main(@builtin(global_invocation_id) gid: vec3<u32>) {
  let s = max(pc.scale, 1u);
  let hi = vec2<i32>(i32(gid.x), i32(gid.y));
  let w_hi = i32(256u * s);
  let h_hi = i32(192u * s);
  if (hi.x >= w_hi || hi.y >= h_hi) { return; }

  let ds_x = hi.x / i32(s);
  let ds_y = hi.y / i32(s);
  let idx = u32(ds_y * 256 + ds_x);
  let meta = scanlines[ds_y];

  var raw3d = vec4<f32>(0.0);
  if (meta.bg0_hofs != -2147483648) {
    let sx_hi = hi.x + meta.bg0_hofs * i32(s);
    if (sx_hi >= 0 && sx_hi < w_hi) {
      raw3d = textureLoad(post3dTex, vec2<i32>(sx_hi, hi.y), 0);
    }
  }
  let rgb3d = vec3<u32>(clamp(round(raw3d.rgb * 63.0), vec3<f32>(0.0), vec3<f32>(63.0)));
  let a3d = u32(clamp(round(raw3d.a * 31.0), 0.0, 31.0));

  let no3d_word = eng_a_no3d[idx];
  let info_word = eng_a_3d_info[idx];
  let mode = (info_word >> 24u) & 3u;
  var comp_a: vec3<u32>;

  let lcdc_bank_a = (meta.disp_flags >> 8u) & 0xFu;
  if (lcdc_bank_a < 4u && ((pc.valid_capture_mask & (1u << lcdc_bank_a)) != 0u)) {
    let cap_c = fetch_capture(lcdc_bank_a, hi);
    comp_a = vec3<u32>(clamp(round(cap_c.rgb * 63.0), vec3<f32>(0.0), vec3<f32>(63.0)));
  } else if (mode == 0u || a3d == 0u) {
    comp_a = unpack_rgb18(no3d_word);
  } else if (mode == 1u) {
    let under = unpack_rgb18(info_word);
    if ((info_word & (1u << 26u)) != 0u) {
      comp_a = color_blend5(rgb3d, under, a3d);
    } else if ((info_word & (1u << 27u)) != 0u) {
      let effect = (meta.blend_cnt >> 6u) & 3u;
      let evy = (meta.eva_evb_evy >> 16u) & 0x1Fu;
      if (effect == 2u) {
        comp_a = color_bright_up(rgb3d, evy, 8u);
      } else if (effect == 3u) {
        comp_a = color_bright_down(rgb3d, evy, 7u);
      } else {
        comp_a = rgb3d;
      }
    } else {
      comp_a = rgb3d;
    }
  } else if (mode == 2u) {
    let over = unpack_rgb18(info_word);
    let eva = meta.eva_evb_evy & 0x1Fu;
    let evb = (meta.eva_evb_evy >> 8u) & 0x1Fu;
    comp_a = color_blend4(over, rgb3d, eva, evb);
  } else {
    let over = unpack_rgb18(info_word);
    let eva = (info_word >> 26u) & 0x1Fu;
    let evb = select(0u, 16u - eva, eva <= 16u);
    comp_a = color_blend4(over, rgb3d, eva, evb);
  }

  let b_word = eng_b[idx];
  var comp_b = unpack_rgb18(b_word);
  let cap_bank_b = (meta.disp_flags >> 12u) & 0xFu;
  if ((b_word & (1u << 24u)) != 0u
      && cap_bank_b < 4u
      && meta.cap_b_offset == 0u
      && ((pc.valid_capture_mask & (1u << cap_bank_b)) != 0u)) {
    let cap_c = fetch_capture(cap_bank_b, hi);
    if (cap_c.a > 0.01) {
      comp_b = vec3<u32>(clamp(round(cap_c.rgb * 63.0), vec3<f32>(0.0), vec3<f32>(63.0)));
    }
  }

  let final_a = rgb18_to_rgba8(apply_master_brightness(meta.master_bright_a, comp_a));
  let final_b = rgb18_to_rgba8(apply_master_brightness(meta.master_bright_b, comp_b));

  let screen_swap = (meta.disp_flags & 2u) != 0u;
  if (screen_swap) {
    textureStore(topScreenImg, hi, final_a);
    textureStore(botScreenImg, hi, final_b);
  } else {
    textureStore(topScreenImg, hi, final_b);
    textureStore(botScreenImg, hi, final_a);
  }

  if (pc.capture_dst_bank < 4u) {
    let src_a_is_3d = (pc.capture_flags & 1u) != 0u;
    let cap_mode = (pc.capture_flags >> 1u) & 3u;
    let src_a = select(
      vec4<f32>(vec3<f32>(comp_a) / 63.0, 1.0),
      vec4<f32>(vec3<f32>(rgb3d) / 63.0, select(0.0, 1.0, a3d > 0u)),
      src_a_is_3d,
    );
    var cap_out = src_a;
    if (cap_mode >= 2u) {
      let eva = (pc.capture_flags >> 8u) & 0x1Fu;
      let evb = (pc.capture_flags >> 16u) & 0x1Fu;
      let src_b_bank = (pc.capture_flags >> 24u) & 0xFu;
      var src_b = vec4<f32>(0.0);
      if (src_b_bank < 4u && ((pc.valid_capture_mask & (1u << src_b_bank)) != 0u)) {
        src_b = fetch_capture(src_b_bank, hi);
      }
      let fa = f32(eva) / 16.0;
      let fb = f32(evb) / 16.0;
      let blended = clamp(src_a.rgb * src_a.a * fa + src_b.rgb * src_b.a * fb, vec3<f32>(0.0), vec3<f32>(1.0));
      let out_a = select(0.0, 1.0, (eva > 0u && src_a.a > 0.01) || (evb > 0u && src_b.a > 0.01));
      cap_out = vec4<f32>(blended, out_a);
    }
    textureStore(captureOutImg, hi, cap_out);
  }
}
`;

const WGSL_PRESENT = /* wgsl */ `
struct PresentUniforms {
  out_w: u32,
  out_h: u32,
  fxaa_enabled: u32,
  num_rects: u32,
  rotation: u32,
  pad0: u32,
  pad1: u32,
  pad2: u32,
  rects: array<vec4<i32>, 3>,
  screens: vec4<u32>,
};

@group(0) @binding(0) var<uniform> p: PresentUniforms;
@group(0) @binding(1) var topScreenTex: texture_2d<f32>;
@group(0) @binding(2) var botScreenTex: texture_2d<f32>;
@group(0) @binding(3) var linSampler: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
  let x = f32(i32(vid & 1u) * 4 - 1);
  let y = f32(1 - i32(vid & 2u) * 2);
  return vec4<f32>(x, y, 0.0, 1.0);
}

fn luma(rgb: vec3<f32>) -> f32 {
  return dot(rgb, vec3<f32>(0.299, 0.587, 0.114));
}

fn sample_screen(which: u32, uv: vec2<f32>) -> vec3<f32> {
  if (which == 0u) {
    return textureSampleLevel(topScreenTex, linSampler, uv, 0.0).rgb;
  }
  return textureSampleLevel(botScreenTex, linSampler, uv, 0.0).rgb;
}

fn sample_fxaa(which: u32, uv: vec2<f32>, rcp_frame: vec2<f32>) -> vec3<f32> {
  let rgb_m  = sample_screen(which, uv);
  let rgb_nw = sample_screen(which, uv + vec2<f32>(-1.0, -1.0) * rcp_frame);
  let rgb_ne = sample_screen(which, uv + vec2<f32>( 1.0, -1.0) * rcp_frame);
  let rgb_sw = sample_screen(which, uv + vec2<f32>(-1.0,  1.0) * rcp_frame);
  let rgb_se = sample_screen(which, uv + vec2<f32>( 1.0,  1.0) * rcp_frame);

  let luma_m  = luma(rgb_m);
  let luma_nw = luma(rgb_nw);
  let luma_ne = luma(rgb_ne);
  let luma_sw = luma(rgb_sw);
  let luma_se = luma(rgb_se);

  let luma_min = min(luma_m, min(min(luma_nw, luma_ne), min(luma_sw, luma_se)));
  let luma_max = max(luma_m, max(max(luma_nw, luma_ne), max(luma_sw, luma_se)));
  let range = luma_max - luma_min;
  if (range < max(0.0312, luma_max * 0.125)) {
    return rgb_m;
  }

  var dir = vec2<f32>(
    -((luma_nw + luma_ne) - (luma_sw + luma_se)),
     ((luma_nw + luma_sw) - (luma_ne + luma_se)),
  );
  let dir_reduce = max((luma_nw + luma_ne + luma_sw + luma_se) * (0.25 * 0.125), 1.0 / 128.0);
  let rcp_dir_min = 1.0 / (min(abs(dir.x), abs(dir.y)) + dir_reduce);
  dir = clamp(dir * rcp_dir_min, vec2<f32>(-8.0), vec2<f32>(8.0)) * rcp_frame;

  let rgb_a = 0.5 * (
    sample_screen(which, uv + dir * (1.0 / 3.0 - 0.5)) +
    sample_screen(which, uv + dir * (2.0 / 3.0 - 0.5))
  );
  let rgb_b = rgb_a * 0.5 + 0.25 * (
    sample_screen(which, uv + dir * -0.5) +
    sample_screen(which, uv + dir *  0.5)
  );
  let luma_b = luma(rgb_b);
  return select(rgb_b, rgb_a, luma_b < luma_min || luma_b > luma_max);
}

@fragment
fn fs_main(@builtin(position) fc: vec4<f32>) -> @location(0) vec4<f32> {
  let gx = u32(fc.x);
  let gy = u32(fc.y);
  var px: i32;
  var py: i32;
  if (p.rotation == 1u) {
    px = i32(gy);
    py = i32(p.out_w - 1u - gx);
  } else if (p.rotation == 2u) {
    px = i32(p.out_w - 1u - gx);
    py = i32(p.out_h - 1u - gy);
  } else if (p.rotation == 3u) {
    px = i32(p.out_h - 1u - gy);
    py = i32(gx);
  } else {
    px = i32(gx);
    py = i32(gy);
  }

  for (var i = 0u; i < p.num_rects; i++) {
    let r = p.rects[i];
    if (px >= r.x && px < r.x + r.z && py >= r.y && py < r.y + r.w) {
      let uv = (vec2<f32>(f32(px - r.x), f32(py - r.y)) + vec2<f32>(0.5)) / vec2<f32>(f32(r.z), f32(r.w));
      let which = select(select(p.screens.z, p.screens.y, i == 1u), p.screens.x, i == 0u);
      if (p.fxaa_enabled != 0u) {
        let dims = vec2<f32>(textureDimensions(topScreenTex, 0));
        return vec4<f32>(sample_fxaa(which, uv, vec2<f32>(1.0) / dims), 1.0);
      }
      return vec4<f32>(sample_screen(which, uv), 1.0);
    }
  }
  return vec4<f32>(0.0, 0.0, 0.0, 1.0);
}
`;

// ---------------------------------------------------------------------------
// WebGPU DS3D Renderer
// ---------------------------------------------------------------------------

class WebGpuDsRenderer {
  constructor({ canvas, device, context, format }) {
    this._canvas = canvas;
    this._device = device;
    this._context = context;
    this._canvasFormat = format;
    this._maxScale = Math.max(1, Math.min(8, Math.floor(device.limits.maxTextureDimension2D / DS_WIDTH)));
    this._scale = 0;
    this._destroyed = false;

    // Static / growable GPU buffers
    this._u3dBuf = device.createBuffer({
      size: DS3D_UNIFORMS_BYTES,
      usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
    });
    this._texVramBuf = device.createBuffer({
      size: TEX_VRAM_BYTES,
      usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
    });
    this._texPalBuf = device.createBuffer({
      size: TEX_PAL_BYTES,
      usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
    });
    this._polyCap = 2048 * DS3D_POLYGON_BYTES;
    this._polyBuf = device.createBuffer({
      size: this._polyCap,
      usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
    });
    this._vertCap = 8192 * DS3D_VERTEX_BYTES;
    this._vertBuf = device.createBuffer({
      size: this._vertCap,
      usage: GPUBufferUsage.VERTEX | GPUBufferUsage.COPY_DST,
    });
    this._idxCap = 16384 * 4;
    this._idxBuf = device.createBuffer({
      size: this._idxCap,
      usage: GPUBufferUsage.INDEX | GPUBufferUsage.COPY_DST,
    });

    // Dynamic uniform slots for poly3d pass modes (0=opaque, 1=shadow_mask, 2=shadow_poly, 3=trans)
    // Pre-populated once!
    this._passUniStride = 256;
    this._passUniBuf = device.createBuffer({
      size: 8 * this._passUniStride,
      usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
    });
    const passData = new Uint32Array((8 * this._passUniStride) / 4);
    for (let mode = 0; mode < 4; mode++) {
      for (let ab = 0; ab < 2; ab++) {
        const slot = mode * 2 + ab;
        const base = (slot * this._passUniStride) / 4;
        passData[base] = mode;
        passData[base + 1] = ab;
      }
    }
    device.queue.writeBuffer(this._passUniBuf, 0, passData);

    // 2D layer buffers (fixed 256x192)
    this._engANo3dBuf = device.createBuffer({
      size: DS_PIXELS * 4,
      usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
    });
    this._engA3dInfoBuf = device.createBuffer({
      size: DS_PIXELS * 4,
      usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
    });
    this._engBBuf = device.createBuffer({
      size: DS_PIXELS * 4,
      usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
    });
    this._scanlinesBuf = device.createBuffer({
      size: DS_HEIGHT * DS3D_SCANLINE_BYTES,
      usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
    });
    this._compUniBuf = device.createBuffer({
      size: 16,
      usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
    });
    this._presentUniBuf = device.createBuffer({
      size: 96,
      usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
    });
    this._compUniU32 = new Uint32Array(4);
    this._presentUniBufCpu = new ArrayBuffer(96);
    this._presentUniU32 = new Uint32Array(this._presentUniBufCpu);
    this._presentUniI32 = new Int32Array(this._presentUniBufCpu);

    this._dummyAttrTex = device.createTexture({
      size: [1, 1],
      format: "r32uint",
      usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST,
    });
    this._dummyAttrView = this._dummyAttrTex.createView();

    this._linSampler = device.createSampler({
      magFilter: "linear",
      minFilter: "linear",
      addressModeU: "clamp-to-edge",
      addressModeV: "clamp-to-edge",
    });

    // Bind group layouts
    this._clearBgl = device.createBindGroupLayout({
      entries: [
        { binding: 0, visibility: GPUShaderStage.FRAGMENT, buffer: { type: "uniform" } },
        { binding: 1, visibility: GPUShaderStage.FRAGMENT, buffer: { type: "read-only-storage" } },
      ],
    });
    this._polyBgl = device.createBindGroupLayout({
      entries: [
        { binding: 0, visibility: GPUShaderStage.FRAGMENT, buffer: { type: "uniform" } },
        { binding: 1, visibility: GPUShaderStage.FRAGMENT, buffer: { type: "read-only-storage" } },
        { binding: 2, visibility: GPUShaderStage.FRAGMENT, buffer: { type: "read-only-storage" } },
        { binding: 3, visibility: GPUShaderStage.FRAGMENT, buffer: { type: "read-only-storage" } },
        { binding: 4, visibility: GPUShaderStage.FRAGMENT, texture: { sampleType: "uint" } },
        { binding: 5, visibility: GPUShaderStage.FRAGMENT, buffer: { type: "uniform", hasDynamicOffset: true } },
      ],
    });
    this._postBgl = device.createBindGroupLayout({
      entries: [
        { binding: 0, visibility: GPUShaderStage.FRAGMENT, buffer: { type: "uniform" } },
        { binding: 1, visibility: GPUShaderStage.FRAGMENT, texture: { sampleType: "float" } },
        { binding: 2, visibility: GPUShaderStage.FRAGMENT, texture: { sampleType: "uint" } },
        { binding: 3, visibility: GPUShaderStage.FRAGMENT, texture: { sampleType: "depth" } },
      ],
    });
    this._compBgl = device.createBindGroupLayout({
      entries: [
        { binding: 0, visibility: GPUShaderStage.COMPUTE, buffer: { type: "uniform" } },
        { binding: 1, visibility: GPUShaderStage.COMPUTE, buffer: { type: "read-only-storage" } },
        { binding: 2, visibility: GPUShaderStage.COMPUTE, buffer: { type: "read-only-storage" } },
        { binding: 3, visibility: GPUShaderStage.COMPUTE, buffer: { type: "read-only-storage" } },
        { binding: 4, visibility: GPUShaderStage.COMPUTE, buffer: { type: "read-only-storage" } },
        { binding: 5, visibility: GPUShaderStage.COMPUTE, texture: { sampleType: "float" } },
        { binding: 6, visibility: GPUShaderStage.COMPUTE, texture: { sampleType: "float" } },
        { binding: 7, visibility: GPUShaderStage.COMPUTE, texture: { sampleType: "float" } },
        { binding: 8, visibility: GPUShaderStage.COMPUTE, texture: { sampleType: "float" } },
        { binding: 9, visibility: GPUShaderStage.COMPUTE, texture: { sampleType: "float" } },
        { binding: 10, visibility: GPUShaderStage.COMPUTE, storageTexture: { access: "write-only", format: "rgba8unorm" } },
        { binding: 11, visibility: GPUShaderStage.COMPUTE, storageTexture: { access: "write-only", format: "rgba8unorm" } },
        { binding: 12, visibility: GPUShaderStage.COMPUTE, storageTexture: { access: "write-only", format: "rgba8unorm" } },
      ],
    });
    this._presentBgl = device.createBindGroupLayout({
      entries: [
        { binding: 0, visibility: GPUShaderStage.FRAGMENT, buffer: { type: "uniform" } },
        { binding: 1, visibility: GPUShaderStage.FRAGMENT, texture: { sampleType: "float" } },
        { binding: 2, visibility: GPUShaderStage.FRAGMENT, texture: { sampleType: "float" } },
        { binding: 3, visibility: GPUShaderStage.FRAGMENT, sampler: { type: "filtering" } },
      ],
    });

    // Shader modules & static pipelines
    this._clearMod = device.createShaderModule({ code: WGSL_CLEAR_3D });
    this._polyMod = device.createShaderModule({ code: WGSL_POLY_3D });
    const postMod = device.createShaderModule({ code: WGSL_POST_3D });
    const compMod = device.createShaderModule({ code: WGSL_COMPOSITE_2D });
    const presMod = device.createShaderModule({ code: WGSL_PRESENT });

    const clearLayout = device.createPipelineLayout({ bindGroupLayouts: [this._clearBgl] });
    this._clearPipe = device.createRenderPipeline({
      layout: clearLayout,
      vertex: { module: this._clearMod, entryPoint: "vs_main" },
      fragment: {
        module: this._clearMod,
        entryPoint: "fs_main",
        targets: [{ format: "rgba8unorm" }, { format: "r32uint" }],
      },
      depthStencil: {
        format: "depth24plus-stencil8",
        depthWriteEnabled: true,
        depthCompare: "always",
        stencilFront: { compare: "always", failOp: "replace", depthFailOp: "replace", passOp: "replace" },
        stencilBack: { compare: "always", failOp: "replace", depthFailOp: "replace", passOp: "replace" },
        stencilReadMask: 0xff,
        stencilWriteMask: 0xff,
      },
      primitive: { topology: "triangle-list" },
    });

    this._shadowClearPipe = device.createRenderPipeline({
      layout: clearLayout,
      vertex: { module: this._clearMod, entryPoint: "vs_main" },
      fragment: {
        module: this._clearMod,
        entryPoint: "fs_shadow_clear",
        targets: [{ format: "rgba8unorm", writeMask: 0 }],
      },
      depthStencil: {
        format: "depth24plus-stencil8",
        depthWriteEnabled: false,
        depthCompare: "always",
        stencilFront: { compare: "always", failOp: "zero", depthFailOp: "zero", passOp: "zero" },
        stencilBack: { compare: "always", failOp: "zero", depthFailOp: "zero", passOp: "zero" },
        stencilReadMask: 0x00,
        stencilWriteMask: 0x40,
      },
      primitive: { topology: "triangle-list" },
    });

    this._polyLayout = device.createPipelineLayout({ bindGroupLayouts: [this._polyBgl] });
    this._polyPipes = new Map();

    this._postPipe = device.createRenderPipeline({
      layout: device.createPipelineLayout({ bindGroupLayouts: [this._postBgl] }),
      vertex: { module: postMod, entryPoint: "vs_main" },
      fragment: { module: postMod, entryPoint: "fs_main", targets: [{ format: "rgba8unorm" }] },
      primitive: { topology: "triangle-list" },
    });

    this._compPipe = device.createComputePipeline({
      layout: device.createPipelineLayout({ bindGroupLayouts: [this._compBgl] }),
      compute: { module: compMod, entryPoint: "cs_main" },
    });

    this._presentPipe = device.createRenderPipeline({
      layout: device.createPipelineLayout({ bindGroupLayouts: [this._presentBgl] }),
      vertex: { module: presMod, entryPoint: "vs_main" },
      fragment: { module: presMod, entryPoint: "fs_main", targets: [{ format }] },
      primitive: { topology: "triangle-list" },
    });

    this._clearBg = device.createBindGroup({
      layout: this._clearBgl,
      entries: [
        { binding: 0, resource: { buffer: this._u3dBuf } },
        { binding: 1, resource: { buffer: this._texVramBuf } },
      ],
    });

    this._captureBanks = [null, null, null, null];
    this._captureViews = [null, null, null, null];
    this._ensureScale(2);
    this._prewarmPipelines();
  }

  _polyVertexBuffers() {
    return [{
      arrayStride: DS3D_VERTEX_BYTES,
      attributes: [
        { shaderLocation: 0, offset: 0, format: "sint32x2" },
        { shaderLocation: 1, offset: 8, format: "sint32" },
        { shaderLocation: 2, offset: 12, format: "float32" },
        { shaderLocation: 3, offset: 16, format: "uint16x4" },
        { shaderLocation: 4, offset: 24, format: "sint16x2" },
      ],
    }];
  }

  // key bits:
  // kind: 0=opaque, 1=shadow_mask, 2=shadow_poly, 3=trans_empty, 4=trans_blend, 5=trans_replace
  // isLine: 0|1, depthEqual: 0|1, depthWrite: 0|1
  _polyDescriptor(kind, isLine, depthEqual, depthWrite) {
    const topology = isLine ? "line-list" : "triangle-list";
    const depthCmp = depthEqual ? "less-equal" : "less";
    const dsAlphaBlend = {
      color: { operation: "add", srcFactor: "src-alpha", dstFactor: "one-minus-src-alpha" },
      alpha: { operation: "max", srcFactor: "one", dstFactor: "one" },
    };

    if (kind === 0) {
      // Pass 1 Opaque (2 color targets: rgba8unorm + r32uint)
      return {
        layout: this._polyLayout,
        vertex: { module: this._polyMod, entryPoint: "vs_main", buffers: this._polyVertexBuffers() },
        fragment: {
          module: this._polyMod,
          entryPoint: "fs_pass1",
          targets: [{ format: "rgba8unorm" }, { format: "r32uint" }],
        },
        depthStencil: {
          format: "depth24plus-stencil8",
          depthWriteEnabled: true,
          depthCompare: depthCmp,
          stencilFront: { compare: "always", failOp: "keep", depthFailOp: "keep", passOp: "replace" },
          stencilBack: { compare: "always", failOp: "keep", depthFailOp: "keep", passOp: "replace" },
          stencilReadMask: 0x00,
          stencilWriteMask: 0x80,
        },
        primitive: { topology, cullMode: "none" },
      };
    }

    let targets;
    let depthStencil;
    if (kind === 1) {
      // Shadow mask: sets stencil bit 6 (0x40) on depth fail, writes no color/depth.
      targets = [{ format: "rgba8unorm", writeMask: 0 }];
      depthStencil = {
        format: "depth24plus-stencil8",
        depthWriteEnabled: false,
        depthCompare: "less",
        stencilFront: { compare: "always", failOp: "keep", depthFailOp: "replace", passOp: "keep" },
        stencilBack: { compare: "always", failOp: "keep", depthFailOp: "replace", passOp: "keep" },
        stencilReadMask: 0x00,
        stencilWriteMask: 0x40,
      };
    } else if (kind === 2) {
      // Shadow poly: draws where stencil bit 6 == 0x40 and zeros bit 6.
      targets = [{ format: "rgba8unorm", blend: dsAlphaBlend }];
      depthStencil = {
        format: "depth24plus-stencil8",
        depthWriteEnabled: false,
        depthCompare: "less-equal",
        stencilFront: { compare: "equal", failOp: "keep", depthFailOp: "keep", passOp: "zero" },
        stencilBack: { compare: "equal", failOp: "keep", depthFailOp: "keep", passOp: "zero" },
        stencilReadMask: 0x40,
        stencilWriteMask: 0x40,
      };
    } else if (kind === 3) {
      // Translucent T-empty: passes where (dst & 0x80) != (ref & 0x80) (i.e. dst bit 7 == 0),
      // writes 0x80 | poly_id into bits 7 + 0..5 (writeMask = 0xBF), unblended.
      targets = [{ format: "rgba8unorm" }];
      depthStencil = {
        format: "depth24plus-stencil8",
        depthWriteEnabled: !!depthWrite,
        depthCompare: depthCmp,
        stencilFront: { compare: "not-equal", failOp: "keep", depthFailOp: "keep", passOp: "replace" },
        stencilBack: { compare: "not-equal", failOp: "keep", depthFailOp: "keep", passOp: "replace" },
        stencilReadMask: 0x80,
        stencilWriteMask: 0xbf,
      };
    } else if (kind === 4) {
      // Translucent T-blend: passes where (dst & 0x3F) != poly_id, writes poly_id (0x3F), DS alpha blend.
      targets = [{ format: "rgba8unorm", blend: dsAlphaBlend }];
      depthStencil = {
        format: "depth24plus-stencil8",
        depthWriteEnabled: !!depthWrite,
        depthCompare: depthCmp,
        stencilFront: { compare: "not-equal", failOp: "keep", depthFailOp: "keep", passOp: "replace" },
        stencilBack: { compare: "not-equal", failOp: "keep", depthFailOp: "keep", passOp: "replace" },
        stencilReadMask: 0x3f,
        stencilWriteMask: 0x3f,
      };
    } else {
      // Translucent T-replace (alpha blend off): passes where (dst & 0x3F) != poly_id, writes 0x80 | poly_id (0xBF).
      targets = [{ format: "rgba8unorm" }];
      depthStencil = {
        format: "depth24plus-stencil8",
        depthWriteEnabled: !!depthWrite,
        depthCompare: depthCmp,
        stencilFront: { compare: "not-equal", failOp: "keep", depthFailOp: "keep", passOp: "replace" },
        stencilBack: { compare: "not-equal", failOp: "keep", depthFailOp: "keep", passOp: "replace" },
        stencilReadMask: 0x3f,
        stencilWriteMask: 0xbf,
      };
    }

    return {
      layout: this._polyLayout,
      vertex: { module: this._polyMod, entryPoint: "vs_main", buffers: this._polyVertexBuffers() },
      fragment: { module: this._polyMod, entryPoint: "fs_pass2", targets },
      depthStencil,
      primitive: { topology, cullMode: "none" },
    };
  }

  _getPolyPipeline(kind, isLine, depthEqual, depthWrite) {
    const key = (kind << 3) | ((isLine ? 1 : 0) << 2) | ((depthEqual ? 1 : 0) << 1) | (depthWrite ? 1 : 0);
    let pipe = this._polyPipes.get(key);
    if (pipe) return pipe;
    pipe = this._device.createRenderPipeline(this._polyDescriptor(kind, isLine, depthEqual, depthWrite));
    this._polyPipes.set(key, pipe);
    return pipe;
  }

  _prewarmPipelines() {
    if (typeof this._device.createRenderPipelineAsync !== "function") return;
    const combos = [
      [0, 0, 0, 1], [0, 0, 1, 1],
      [1, 0, 0, 0], [2, 0, 1, 0],
      [3, 0, 0, 0], [3, 0, 0, 1],
      [4, 0, 0, 0], [4, 0, 0, 1], [4, 0, 1, 0],
      [5, 0, 0, 0], [5, 0, 0, 1],
    ];
    for (const [kind, isLine, depthEqual, depthWrite] of combos) {
      const key = (kind << 3) | (isLine << 2) | (depthEqual << 1) | depthWrite;
      if (this._polyPipes.has(key)) continue;
      this._device.createRenderPipelineAsync(this._polyDescriptor(kind, isLine, depthEqual, depthWrite))
        .then((pipe) => {
          if (!this._destroyed && !this._polyPipes.has(key)) {
            this._polyPipes.set(key, pipe);
          }
        })
        .catch(() => {});
    }
  }

  _rebuildDynamicBindGroups() {
    if (!this._attr3dView) return;
    this._polyPass1Bg = this._device.createBindGroup({
      layout: this._polyBgl,
      entries: [
        { binding: 0, resource: { buffer: this._u3dBuf } },
        { binding: 1, resource: { buffer: this._texVramBuf } },
        { binding: 2, resource: { buffer: this._texPalBuf } },
        { binding: 3, resource: { buffer: this._polyBuf } },
        { binding: 4, resource: this._dummyAttrView },
        { binding: 5, resource: { buffer: this._passUniBuf, size: 16 } },
      ],
    });
    this._polyPass2Bg = this._device.createBindGroup({
      layout: this._polyBgl,
      entries: [
        { binding: 0, resource: { buffer: this._u3dBuf } },
        { binding: 1, resource: { buffer: this._texVramBuf } },
        { binding: 2, resource: { buffer: this._texPalBuf } },
        { binding: 3, resource: { buffer: this._polyBuf } },
        { binding: 4, resource: this._attr3dView },
        { binding: 5, resource: { buffer: this._passUniBuf, size: 16 } },
      ],
    });
    this._postBg = this._device.createBindGroup({
      layout: this._postBgl,
      entries: [
        { binding: 0, resource: { buffer: this._u3dBuf } },
        { binding: 1, resource: this._color3dView },
        { binding: 2, resource: this._attr3dView },
        { binding: 3, resource: this._depthOnlyView },
      ],
    });
    this._compBg = this._device.createBindGroup({
      layout: this._compBgl,
      entries: [
        { binding: 0, resource: { buffer: this._compUniBuf } },
        { binding: 1, resource: { buffer: this._engANo3dBuf } },
        { binding: 2, resource: { buffer: this._engA3dInfoBuf } },
        { binding: 3, resource: { buffer: this._engBBuf } },
        { binding: 4, resource: { buffer: this._scanlinesBuf } },
        { binding: 5, resource: this._post3dView },
        { binding: 6, resource: this._captureViews[0] },
        { binding: 7, resource: this._captureViews[1] },
        { binding: 8, resource: this._captureViews[2] },
        { binding: 9, resource: this._captureViews[3] },
        { binding: 10, resource: this._topScreenView },
        { binding: 11, resource: this._botScreenView },
        { binding: 12, resource: this._captureOutView },
      ],
    });
    this._presentBg = this._device.createBindGroup({
      layout: this._presentBgl,
      entries: [
        { binding: 0, resource: { buffer: this._presentUniBuf } },
        { binding: 1, resource: this._topScreenView },
        { binding: 2, resource: this._botScreenView },
        { binding: 3, resource: this._linSampler },
      ],
    });
  }

  _ensureScale(scale) {
    const clamped = Math.max(1, Math.min(this._maxScale, scale));
    if (this._scale === clamped) return;

    this._color3dTex?.destroy();
    this._attr3dTex?.destroy();
    this._depth3dTex?.destroy();
    this._post3dTex?.destroy();
    this._topScreenTex?.destroy();
    this._botScreenTex?.destroy();
    this._captureOutTex?.destroy();
    for (let i = 0; i < 4; i++) this._captureBanks[i]?.destroy();

    this._scale = clamped;
    const w = DS_WIDTH * clamped;
    const h = DS_HEIGHT * clamped;

    this._color3dTex = this._device.createTexture({
      size: [w, h],
      format: "rgba8unorm",
      usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING,
    });
    this._attr3dTex = this._device.createTexture({
      size: [w, h],
      format: "r32uint",
      usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING,
    });
    this._depth3dTex = this._device.createTexture({
      size: [w, h],
      format: "depth24plus-stencil8",
      usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING,
    });
    this._post3dTex = this._device.createTexture({
      size: [w, h],
      format: "rgba8unorm",
      usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING,
    });
    this._topScreenTex = this._device.createTexture({
      size: [w, h],
      format: "rgba8unorm",
      usage: GPUTextureUsage.STORAGE_BINDING | GPUTextureUsage.TEXTURE_BINDING,
    });
    this._botScreenTex = this._device.createTexture({
      size: [w, h],
      format: "rgba8unorm",
      usage: GPUTextureUsage.STORAGE_BINDING | GPUTextureUsage.TEXTURE_BINDING,
    });
    this._captureOutTex = this._device.createTexture({
      size: [w, h],
      format: "rgba8unorm",
      usage: GPUTextureUsage.STORAGE_BINDING | GPUTextureUsage.COPY_SRC,
    });
    for (let i = 0; i < 4; i++) {
      this._captureBanks[i] = this._device.createTexture({
        size: [w, h],
        format: "rgba8unorm",
        usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST,
      });
      this._captureViews[i] = this._captureBanks[i].createView();
    }

    this._color3dView = this._color3dTex.createView();
    this._attr3dView = this._attr3dTex.createView();
    this._depth3dView = this._depth3dTex.createView();
    this._depthOnlyView = this._depth3dTex.createView({ aspect: "depth-only" });
    this._post3dView = this._post3dTex.createView();
    this._topScreenView = this._topScreenTex.createView();
    this._botScreenView = this._botScreenTex.createView();
    this._captureOutView = this._captureOutTex.createView();

    this._rebuildDynamicBindGroups();
  }

  resize() {
    // Output canvas size is driven by DS layout + render_scale in each DS3D packet.
  }

  present(packet) {
    const p = parseDs3dPacket(packet.bytes);
    this._ensureScale(p.scale);
    const s = this._scale;
    const w3d = DS_WIDTH * s;
    const h3d = DS_HEIGHT * s;

    // Grow geometry buffers if needed.
    let needRebind = false;
    if (p.has3d) {
      if (p.polygons.byteLength > this._polyCap) {
        this._polyBuf.destroy();
        this._polyCap = nextPow2(p.polygons.byteLength);
        this._polyBuf = this._device.createBuffer({
          size: this._polyCap,
          usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
        });
        needRebind = true;
      }
      if (p.vertices.byteLength > this._vertCap) {
        this._vertBuf.destroy();
        this._vertCap = nextPow2(p.vertices.byteLength);
        this._vertBuf = this._device.createBuffer({
          size: this._vertCap,
          usage: GPUBufferUsage.VERTEX | GPUBufferUsage.COPY_DST,
        });
      }
      if (p.indices.byteLength > this._idxCap) {
        this._idxBuf.destroy();
        this._idxCap = nextPow2(p.indices.byteLength);
        this._idxBuf = this._device.createBuffer({
          size: this._idxCap,
          usage: GPUBufferUsage.INDEX | GPUBufferUsage.COPY_DST,
        });
      }
      if (needRebind) this._rebuildDynamicBindGroups();

      this._device.queue.writeBuffer(
        this._u3dBuf,
        0,
        p.uniforms3d.buffer,
        p.uniforms3d.byteOffset,
        DS3D_UNIFORMS_BYTES,
      );
      for (const span of p.texSpans) {
        this._device.queue.writeBuffer(
          this._texVramBuf,
          span.offset,
          span.bytes.buffer,
          span.bytes.byteOffset,
          span.bytes.byteLength,
        );
      }
      for (const span of p.palSpans) {
        this._device.queue.writeBuffer(
          this._texPalBuf,
          span.offset,
          span.bytes.buffer,
          span.bytes.byteOffset,
          span.bytes.byteLength,
        );
      }
      if (p.polygons.byteLength > 0) {
        this._device.queue.writeBuffer(this._polyBuf, 0, p.polygons.buffer, p.polygons.byteOffset, p.polygons.byteLength);
      }
      if (p.vertices.byteLength > 0) {
        this._device.queue.writeBuffer(this._vertBuf, 0, p.vertices.buffer, p.vertices.byteOffset, p.vertices.byteLength);
      }
      if (p.indices.byteLength > 0) {
        this._device.queue.writeBuffer(this._idxBuf, 0, p.indices.buffer, p.indices.byteOffset, p.indices.byteLength);
      }
    }

    if (p.has2d) {
      this._device.queue.writeBuffer(this._scanlinesBuf, 0, p.scanlines.buffer, p.scanlines.byteOffset, p.scanlines.byteLength);
      this._device.queue.writeBuffer(this._engANo3dBuf, 0, p.engANo3d.buffer, p.engANo3d.byteOffset, p.engANo3d.byteLength);
      this._device.queue.writeBuffer(this._engA3dInfoBuf, 0, p.engA3dInfo.buffer, p.engA3dInfo.byteOffset, p.engA3dInfo.byteLength);
      this._device.queue.writeBuffer(this._engBBuf, 0, p.engB.buffer, p.engB.byteOffset, p.engB.byteLength);

      this._compUniU32[0] = s;
      this._compUniU32[1] = p.resetCaptures ? 0 : p.validCaptureMask;
      this._compUniU32[2] = p.captureDstBank;
      this._compUniU32[3] = p.captureFlags;
      this._device.queue.writeBuffer(this._compUniBuf, 0, this._compUniU32);
    }

    const encoder = this._device.createCommandEncoder();

    // ---- 3D Passes (Clear + Opaque, Shadow + Translucent, Edge + Fog Post) ----
    if (p.has3d) {
      // Pass 1: Clear + Opaque
      const rp1 = encoder.beginRenderPass({
        colorAttachments: [
          { view: this._color3dView, loadOp: "clear", clearValue: { r: 0, g: 0, b: 0, a: 0 }, storeOp: "store" },
          { view: this._attr3dView, loadOp: "clear", clearValue: { r: 0, g: 0, b: 0, a: 0 }, storeOp: "store" },
        ],
        depthStencilAttachment: {
          view: this._depth3dView,
          depthLoadOp: "clear",
          depthClearValue: 1.0,
          depthStoreOp: "store",
          stencilLoadOp: "clear",
          stencilClearValue: 0,
          stencilStoreOp: "store",
        },
      });
      rp1.setPipeline(this._clearPipe);
      rp1.setBindGroup(0, this._clearBg);
      rp1.setStencilReference(p.clearStencil);
      rp1.draw(3);

      if (p.opaqueBatchCount > 0) {
        rp1.setVertexBuffer(0, this._vertBuf);
        rp1.setIndexBuffer(this._idxBuf, "uint32");
        rp1.setBindGroup(0, this._polyPass1Bg, [0]); // pass_mode=0, alpha_blend=0
        rp1.setStencilReference(0x80);
        let lastPipe = null;
        for (let i = 0; i < p.opaqueBatchCount; i++) {
          const b = i * 4;
          const firstIdx = p.opaqueBatches[b];
          const idxCount = p.opaqueBatches[b + 1];
          const pf = p.opaqueBatches[b + 2];
          const isLine = (pf & (1 << 4)) !== 0;
          const depthEq = (pf & (1 << 5)) !== 0;
          const pipe = this._getPolyPipeline(0, isLine, depthEq, true);
          if (pipe !== lastPipe) {
            rp1.setPipeline(pipe);
            lastPipe = pipe;
          }
          rp1.drawIndexed(idxCount, 1, firstIdx, 0, 0);
        }
      }
      rp1.end();

      // Pass 2: Shadow Volumes + Translucent Polygons
      if (p.pass2BatchCount > 0) {
        const alphaBlendOn = (p.dispCnt3d & (1 << 3)) !== 0;
        const rp2 = encoder.beginRenderPass({
          colorAttachments: [{ view: this._color3dView, loadOp: "load", storeOp: "store" }],
          depthStencilAttachment: {
            view: this._depth3dView,
            depthLoadOp: "load",
            depthStoreOp: "store",
            stencilLoadOp: "load",
            stencilStoreOp: "store",
          },
        });
        rp2.setVertexBuffer(0, this._vertBuf);
        rp2.setIndexBuffer(this._idxBuf, "uint32");

        for (let i = 0; i < p.pass2BatchCount; i++) {
          const b = i * 4;
          const firstIdx = p.pass2Batches[b];
          const idxCount = p.pass2Batches[b + 1];
          const pf = p.pass2Batches[b + 2];
          const kind = pf & 0xf;
          const isLine = (pf & (1 << 4)) !== 0;
          const depthEq = (pf & (1 << 5)) !== 0;
          const depthWr = (pf & (1 << 6)) !== 0;
          const clearSh = (pf & (1 << 7)) !== 0;
          const polyId = (pf >>> 8) & 0x3f;

          if (kind === BATCH_SHADOW_MASK) {
            if (clearSh) {
              rp2.setPipeline(this._shadowClearPipe);
              rp2.setBindGroup(0, this._clearBg);
              rp2.setStencilReference(0);
              rp2.draw(3);
            }
            rp2.setPipeline(this._getPolyPipeline(1, isLine, false, false));
            rp2.setBindGroup(0, this._polyPass2Bg, [(1 * 2) * this._passUniStride]);
            rp2.setStencilReference(0x40);
            rp2.drawIndexed(idxCount, 1, firstIdx, 0, 0);
          } else if (kind === BATCH_SHADOW_POLY) {
            rp2.setPipeline(this._getPolyPipeline(2, isLine, true, false));
            rp2.setBindGroup(0, this._polyPass2Bg, [(2 * 2 + (alphaBlendOn ? 1 : 0)) * this._passUniStride]);
            rp2.setStencilReference(0x40);
            rp2.drawIndexed(idxCount, 1, firstIdx, 0, 0);
          } else if (kind === BATCH_TRANSLUCENT) {
            const slotOff = (3 * 2 + (alphaBlendOn ? 1 : 0)) * this._passUniStride;
            rp2.setBindGroup(0, this._polyPass2Bg, [slotOff]);
            if (alphaBlendOn) {
              if (p.clearHasZeroAlpha) {
                rp2.setPipeline(this._getPolyPipeline(3, isLine, depthEq, depthWr));
                rp2.setStencilReference(0x80 | polyId);
                rp2.drawIndexed(idxCount, 1, firstIdx, 0, 0);
              }
              rp2.setPipeline(this._getPolyPipeline(4, isLine, depthEq, depthWr));
              rp2.setStencilReference(polyId);
              rp2.drawIndexed(idxCount, 1, firstIdx, 0, 0);
            } else {
              rp2.setPipeline(this._getPolyPipeline(5, isLine, depthEq, depthWr));
              rp2.setStencilReference(0x80 | polyId);
              rp2.drawIndexed(idxCount, 1, firstIdx, 0, 0);
            }
          }
        }
        rp2.end();
      }

      // Pass 3: Edge Marking + Depth Fog Post-Pass
      const rp3 = encoder.beginRenderPass({
        colorAttachments: [{ view: this._post3dView, loadOp: "clear", clearValue: { r: 0, g: 0, b: 0, a: 0 }, storeOp: "store" }],
      });
      rp3.setPipeline(this._postPipe);
      rp3.setBindGroup(0, this._postBg);
      rp3.draw(3);
      rp3.end();
    }

    // ---- Pass 4: 2D + 3D Layered Compositor ----
    if (p.has2d) {
      const cp = encoder.beginComputePass();
      cp.setPipeline(this._compPipe);
      cp.setBindGroup(0, this._compBg);
      cp.dispatchWorkgroups(Math.ceil(w3d / 16), Math.ceil(h3d / 16));
      cp.end();

      if (p.captureDstBank < 4) {
        encoder.copyTextureToTexture(
          { texture: this._captureOutTex },
          { texture: this._captureBanks[p.captureDstBank] },
          [w3d, h3d, 1],
        );
      }
    }

    // ---- Pass 5: Layout + Rotation + FXAA Present Pass directly to Canvas ----
    if (this._canvas.width !== p.outW || this._canvas.height !== p.outH) {
      this._canvas.width = p.outW;
      this._canvas.height = p.outH;
    }

    const pu = this._presentUniU32;
    const pi = this._presentUniI32;
    pu[0] = p.outW;
    pu[1] = p.outH;
    pu[2] = p.fxaa ? 1 : 0;
    pu[3] = p.numRects;
    pu[4] = p.rotation;
    pu[5] = 0;
    pu[6] = 0;
    pu[7] = 0;
    for (let i = 0; i < 3; i++) {
      pi[8 + i * 4 + 0] = p.rects[i][0];
      pi[8 + i * 4 + 1] = p.rects[i][1];
      pi[8 + i * 4 + 2] = p.rects[i][2];
      pi[8 + i * 4 + 3] = p.rects[i][3];
    }
    pu[20] = p.screens[0];
    pu[21] = p.screens[1];
    pu[22] = p.screens[2];
    pu[23] = 0;
    this._device.queue.writeBuffer(this._presentUniBuf, 0, this._presentUniBufCpu);

    const swapView = this._context.getCurrentTexture().createView();
    const dp = encoder.beginRenderPass({
      colorAttachments: [{
        view: swapView,
        loadOp: "clear",
        clearValue: { r: 0, g: 0, b: 0, a: 1 },
        storeOp: "store",
      }],
    });
    dp.setPipeline(this._presentPipe);
    dp.setBindGroup(0, this._presentBg);
    dp.draw(3);
    dp.end();

    this._device.queue.submit([encoder.finish()]);

    return {
      outWidth: p.outW,
      outHeight: p.outH,
      scale: s,
      summary: p.has3d ? `${p.polyCount} polys, ${s}x` : `2D ${s}x`,
    };
  }

  destroy() {
    this._destroyed = true;
    this._u3dBuf?.destroy();
    this._texVramBuf?.destroy();
    this._texPalBuf?.destroy();
    this._polyBuf?.destroy();
    this._vertBuf?.destroy();
    this._idxBuf?.destroy();
    this._passUniBuf?.destroy();
    this._engANo3dBuf?.destroy();
    this._engA3dInfoBuf?.destroy();
    this._engBBuf?.destroy();
    this._scanlinesBuf?.destroy();
    this._compUniBuf?.destroy();
    this._presentUniBuf?.destroy();
    this._dummyAttrTex?.destroy();
    this._color3dTex?.destroy();
    this._attr3dTex?.destroy();
    this._depth3dTex?.destroy();
    this._post3dTex?.destroy();
    this._topScreenTex?.destroy();
    this._botScreenTex?.destroy();
    this._captureOutTex?.destroy();
    for (let i = 0; i < 4; i++) this._captureBanks[i]?.destroy();
  }
}

// ---------------------------------------------------------------------------
// WebGL2 GLSL ES 3.00 Fallback Shaders & Renderer for DS3D
// ---------------------------------------------------------------------------

function compileGlProgram(gl, vsSrc, fsSrc) {
  const compile = (type, src) => {
    const sh = gl.createShader(type);
    gl.shaderSource(sh, src);
    gl.compileShader(sh);
    if (!gl.getShaderParameter(sh, gl.COMPILE_STATUS)) {
      const log = gl.getShaderInfoLog(sh);
      gl.deleteShader(sh);
      throw new Error(`DS3D WebGL2 shader error: ${log}`);
    }
    return sh;
  };
  const vs = compile(gl.VERTEX_SHADER, vsSrc);
  const fs = compile(gl.FRAGMENT_SHADER, fsSrc);
  const prog = gl.createProgram();
  gl.attachShader(prog, vs);
  gl.attachShader(prog, fs);
  gl.linkProgram(prog);
  gl.deleteShader(vs);
  gl.deleteShader(fs);
  if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) {
    const log = gl.getProgramInfoLog(prog);
    gl.deleteProgram(prog);
    throw new Error(`DS3D WebGL2 link error: ${log}`);
  }
  return prog;
}

const GLSL_FS_TRI_VS = `#version 300 es
out vec2 vUv;
void main() {
  vec2 pos = vec2((gl_VertexID == 1) ? 3.0 : -1.0, (gl_VertexID == 2) ? 3.0 : -1.0);
  vUv = pos * 0.5 + 0.5;
  gl_Position = vec4(pos, 0.0, 1.0);
}
`;

const GLSL_UNIFORMS_BLOCK = `
layout(std140) uniform Uniforms3d {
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

uint c5to6(uint c) {
  return (c == 0u) ? 0u : ((c << 1u) | 1u);
}

uint read_uvec4(uvec4 v, uint lane) {
  if (lane == 0u) return v.x;
  if (lane == 1u) return v.y;
  if (lane == 2u) return v.z;
  return v.w;
}
`;

const GLSL_CLEAR_3D_FS = `#version 300 es
precision highp float;
precision highp int;
precision highp usampler2D;

in vec2 vUv;
layout(location = 0) out vec4 outColor;
layout(location = 1) out uint outAttr;

${GLSL_UNIFORMS_BLOCK}
uniform usampler2D u_tex_vram; // 512x256 R32UI (512 KiB)

uint read_tex_u16(uint byte_addr) {
  uint wi = (byte_addr & 0x7FFFEu) >> 2u;
  uint word = texelFetch(u_tex_vram, ivec2(int(wi & 511u), int(wi >> 9u)), 0).r;
  return ((byte_addr & 2u) != 0u) ? (word >> 16u) : (word & 0xFFFFu);
}

void main() {
  uint poly_id = (u.clear_attr1 >> 24u) & 0x3Fu;
  if ((u.disp_cnt & (1u << 14u)) != 0u) {
    uint px = clamp(uint(vUv.x * 256.0), 0u, 255u);
    uint py = clamp(uint(vUv.y * 192.0), 0u, 191u);
    uint xoff = (((u.clear_attr2 >> 16u) & 0xFFu) + px) & 0xFFu;
    uint yoff = (((u.clear_attr2 >> 24u) & 0xFFu) + py) & 0xFFu;
    uint off = (yoff << 9u) + (xoff << 1u);

    uint val2 = read_tex_u16(0x40000u + off);
    uint val3 = read_tex_u16(0x60000u + off);

    uint r6 = c5to6(val2 & 0x1Fu);
    uint g6 = c5to6((val2 >> 5u) & 0x1Fu);
    uint b6 = c5to6((val2 >> 10u) & 0x1Fu);
    uint a5 = ((val2 & 0x8000u) != 0u) ? 31u : 0u;
    uint z24 = ((val3 & 0x7FFFu) * 0x200u) + 0x1FFu;
    uint fog_bit = ((val3 & 0x8000u) != 0u) ? (1u << 6u) : 0u;

    outColor = vec4(float(r6) / 63.0, float(g6) / 63.0, float(b6) / 63.0, float(a5) / 31.0);
    outAttr = poly_id | fog_bit | ((a5 > 0u) ? (1u << 8u) : 0u);
    gl_FragDepth = float(z24) / 16777216.0;
  } else {
    uint r6 = c5to6(u.clear_attr1 & 0x1Fu);
    uint g6 = c5to6((u.clear_attr1 >> 5u) & 0x1Fu);
    uint b6 = c5to6((u.clear_attr1 >> 10u) & 0x1Fu);
    uint a5 = (u.clear_attr1 >> 16u) & 0x1Fu;
    uint z24 = ((u.clear_attr2 & 0x7FFFu) * 0x200u) + 0x1FFu;
    uint fog_bit = ((u.clear_attr1 & 0x8000u) != 0u) ? (1u << 6u) : 0u;

    outColor = vec4(float(r6) / 63.0, float(g6) / 63.0, float(b6) / 63.0, float(a5) / 31.0);
    outAttr = poly_id | fog_bit | ((a5 > 0u) ? (1u << 8u) : 0u);
    gl_FragDepth = float(z24) / 16777216.0;
  }
}
`;

const GLSL_SHADOW_CLEAR_FS = `#version 300 es
precision highp float;
out vec4 outColor;
void main() { outColor = vec4(0.0); }
`;

const GLSL_POLY_3D_VS = `#version 300 es
layout(location = 0) in ivec2 inPosHires;
layout(location = 1) in int   inDepth24;
layout(location = 2) in float inWClip;
layout(location = 3) in uvec4 inColorPoly;
layout(location = 4) in ivec2 inTexCoords;

out vec3 vColor;
out vec2 vTexCoord;
out float vDepthPersp;
flat out uint vPolyIdx;

void main() {
  float ndc_x = (float(inPosHires.x) / (256.0 * 16.0)) * 2.0 - 1.0;
  float ndc_y = (float(inPosHires.y) / (192.0 * 16.0)) * 2.0 - 1.0;
  float depth_norm = clamp(float(inDepth24) / 16777216.0, 0.0, 1.0);
  float w = max(inWClip, 1.0);

  // Map depth_norm [0..1] into OpenGL clip Z [-w..+w] so gl_FragCoord.z equals linearly
  // interpolated depth_norm across the triangle (exact DS Z-buffer without noperspective).
  gl_Position = vec4(ndc_x * w, ndc_y * w, (depth_norm * 2.0 - 1.0) * w, w);

  vColor = vec3(inColorPoly.rgb) / 8.0;
  vTexCoord = vec2(inTexCoords) / 16.0;
  vDepthPersp = depth_norm;
  vPolyIdx = inColorPoly.w;
}
`;

const GLSL_POLY_3D_FS = `#version 300 es
precision highp float;
precision highp int;
precision highp usampler2D;

in vec3 vColor;
in vec2 vTexCoord;
in float vDepthPersp;
flat in uint vPolyIdx;

layout(location = 0) out vec4 outColor;
layout(location = 1) out uint outAttr;

${GLSL_UNIFORMS_BLOCK}
uniform usampler2D u_tex_vram; // 512x256 R32UI
uniform usampler2D u_tex_pal;  // 256x128 R32UI
uniform usampler2D u_polys;    // 256x8 RGBA32UI
uniform usampler2D u_opaque_attr;
uniform uint u_pass_mode;

uint read_tex_u8(uint byte_addr) {
  uint a = byte_addr & 0x7FFFFu;
  uint wi = a >> 2u;
  uint word = texelFetch(u_tex_vram, ivec2(int(wi & 511u), int(wi >> 9u)), 0).r;
  return (word >> ((a & 3u) * 8u)) & 0xFFu;
}

uint read_tex_u16(uint byte_addr) {
  uint a = byte_addr & 0x7FFFEu;
  uint wi = a >> 2u;
  uint word = texelFetch(u_tex_vram, ivec2(int(wi & 511u), int(wi >> 9u)), 0).r;
  return ((a & 2u) != 0u) ? (word >> 16u) : (word & 0xFFFFu);
}

uint read_pal_u16(uint byte_addr) {
  uint a = byte_addr & 0x1FFFEu;
  uint wi = a >> 2u;
  uint word = texelFetch(u_tex_pal, ivec2(int(wi & 255u), int(wi >> 8u)), 0).r;
  return ((a & 2u) != 0u) ? (word >> 16u) : (word & 0xFFFFu);
}

uint read_toon(uint idx) {
  return read_uvec4(u.toon_table[idx >> 2u], idx & 3u);
}

int wrap_coord(int c, int size, int mask, bool rep, bool flip) {
  if (rep) {
    if (flip && ((c & size) != 0)) return mask - (c & mask);
    return c & mask;
  }
  return clamp(c, 0, mask);
}

uvec4 decode_texel(uint texparam, uint texpal_reg, uint fmt, int s_in, int t_in) {
  uint w_shift = 3u + ((texparam >> 20u) & 7u);
  int w = 1 << w_shift;
  int h = 8 << ((texparam >> 23u) & 7u);
  int s = wrap_coord(s_in, w, w - 1, (texparam & (1u << 16u)) != 0u, (texparam & (1u << 18u)) != 0u);
  int t = wrap_coord(t_in, h, h - 1, (texparam & (1u << 17u)) != 0u, (texparam & (1u << 19u)) != 0u);

  uint vram_base = (texparam & 0xFFFFu) << 3u;
  uint pal_base = (fmt == 2u) ? (texpal_reg << 3u) : (texpal_reg << 4u);
  uint alpha0 = ((texparam & (1u << 29u)) != 0u) ? 0u : 31u;
  uint idx = uint((t << w_shift) + s);

  uint color = 0u;
  uint alpha = 0u;

  if (fmt == 1u) {
    uint px = read_tex_u8(vram_base + idx);
    color = read_pal_u16(pal_base + ((px & 0x1Fu) << 1u));
    alpha = ((px >> 3u) & 0x1Cu) + (px >> 6u);
  } else if (fmt == 2u) {
    uint px = (read_tex_u8(vram_base + (idx >> 2u)) >> ((uint(s) & 3u) << 1u)) & 3u;
    color = read_pal_u16(pal_base + (px << 1u));
    alpha = (px == 0u) ? alpha0 : 31u;
  } else if (fmt == 3u) {
    uint byte_val = read_tex_u8(vram_base + (idx >> 1u));
    uint px = ((s & 1) != 0) ? (byte_val >> 4u) : (byte_val & 0xFu);
    color = read_pal_u16(pal_base + (px << 1u));
    alpha = (px == 0u) ? alpha0 : 31u;
  } else if (fmt == 4u) {
    uint px = read_tex_u8(vram_base + idx);
    color = read_pal_u16(pal_base + (px << 1u));
    alpha = (px == 0u) ? alpha0 : 31u;
  } else if (fmt == 5u) {
    uint block_off = uint(((t & 0x3FC) << (w_shift - 2u)) + (s & 0x3FC));
    uint vramaddr = (vram_base + block_off + uint(t & 3)) & 0x7FFFFu;
    uint slot1addr = 0x20000u + ((vramaddr & 0x1FFFCu) >> 1u);
    if (vramaddr >= 0x40000u) slot1addr += 0x10000u;
    uint val = (vramaddr >= 0x20000u && vramaddr < 0x40000u) ? 0u : (read_tex_u8(vramaddr) >> (2u * uint(s & 3)));
    uint palinfo = read_tex_u16(slot1addr);
    uint paladdr = pal_base + ((palinfo & 0x3FFFu) << 2u);
    uint code = val & 3u;
    uint mode = palinfo >> 14u;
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
        color = (((c0 & 0x1Fu) + (c1 & 0x1Fu)) >> 1u)
          | ((((c0 & 0x3E0u) + (c1 & 0x3E0u)) >> 1u) & 0x3E0u)
          | ((((c0 & 0x7C00u) + (c1 & 0x7C00u)) >> 1u) & 0x7C00u);
      } else if (mode == 3u) {
        uint c0 = read_pal_u16(paladdr);
        uint c1 = read_pal_u16(paladdr + 2u);
        color = (((c0 & 0x1Fu) * 5u + (c1 & 0x1Fu) * 3u) >> 3u)
          | ((((c0 & 0x3E0u) * 5u + (c1 & 0x3E0u) * 3u) >> 3u) & 0x3E0u)
          | ((((c0 & 0x7C00u) * 5u + (c1 & 0x7C00u) * 3u) >> 3u) & 0x7C00u);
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
        color = (((c0 & 0x1Fu) * 3u + (c1 & 0x1Fu) * 5u) >> 3u)
          | ((((c0 & 0x3E0u) * 3u + (c1 & 0x3E0u) * 5u) >> 3u) & 0x3E0u)
          | ((((c0 & 0x7C00u) * 3u + (c1 & 0x7C00u) * 5u) >> 3u) & 0x7C00u);
        alpha = 31u;
      } else {
        color = 0u;
        alpha = 0u;
      }
    }
  } else if (fmt == 6u) {
    uint px = read_tex_u8(vram_base + idx);
    color = read_pal_u16(pal_base + ((px & 7u) << 1u));
    alpha = px >> 3u;
  } else if (fmt == 7u) {
    color = read_tex_u16(vram_base + (idx << 1u));
    alpha = ((color & 0x8000u) != 0u) ? 31u : 0u;
  }
  return uvec4(c5to6(color & 0x1Fu), c5to6((color >> 5u) & 0x1Fu), c5to6((color >> 10u) & 0x1Fu), alpha);
}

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
  float cw00 = w00 * max(t00.a, 0.001);
  float cw10 = w10 * max(t10.a, 0.001);
  float cw01 = w01 * max(t01.a, 0.001);
  float cw11 = w11 * max(t11.a, 0.001);
  float wsum = cw00 + cw10 + cw01 + cw11;
  return vec4((t00.rgb * cw00 + t10.rgb * cw10 + t01.rgb * cw01 + t11.rgb * cw11) / wsum, a);
}

vec4 sample_texture(uint texparam, uint texpal_reg, uint fmt, vec2 uv) {
  if (u.tex_filter == 0u) {
    return vec4(decode_texel(texparam, texpal_reg, fmt, int(floor(uv.x)), int(floor(uv.y))));
  }
  if (u.tex_filter == 1u) {
    return sample_bilinear(texparam, texpal_reg, fmt, uv);
  }
  vec2 dx = dFdx(uv);
  vec2 dy = dFdy(uv);
  float lx = dot(dx, dx);
  float ly = dot(dy, dy);
  vec2 major = (lx >= ly) ? dx : dy;
  float major_len = sqrt(max(lx, ly));
  float minor_len = sqrt(min(lx, ly));
  float max_aniso = (u.tex_filter == 2u) ? 4.0 : 16.0;
  int taps = clamp(int(ceil(clamp(major_len / max(minor_len, 0.001), 1.0, max_aniso))), 1, int(max_aniso));
  if (taps <= 1 || major_len < 0.75) {
    return sample_bilinear(texparam, texpal_reg, fmt, uv);
  }
  vec4 accum = vec4(0.0);
  float wsum = 0.0;
  float inv_taps = 1.0 / float(taps);
  for (int i = 0; i < 16; i++) {
    if (i >= taps) break;
    float offset = (float(i) + 0.5) * inv_taps - 0.5;
    vec4 s = sample_bilinear(texparam, texpal_reg, fmt, uv + major * offset);
    float w = max(s.a, 0.001);
    accum.rgb += s.rgb * w;
    accum.a += s.a;
    wsum += w;
  }
  return vec4(accum.rgb / wsum, accum.a * inv_taps);
}

void main() {
  uvec4 poly = texelFetch(u_polys, ivec2(int(vPolyIdx & 255u), int(vPolyIdx >> 8u)), 0);
  uint poly_attr = poly.x;
  uint poly_tex_param = poly.y;
  uint poly_tex_pal = poly.z;
  uint poly_flags = poly.w;
  uint poly_id = (poly_attr >> 24u) & 0x3Fu;

  float depth = ((poly_flags & 1u) != 0u) ? vDepthPersp : gl_FragCoord.z;
  if ((poly_flags & 4u) != 0u) {
    depth = max(depth - (256.0 / 16777216.0), 0.0);
  }
  gl_FragDepth = clamp(depth, 0.0, 1.0);

  if (u_pass_mode == 1u) {
    outColor = vec4(0.0);
    outAttr = 0u;
    return;
  }
  if (u_pass_mode == 2u) {
    uint dst_attr = texelFetch(u_opaque_attr, ivec2(gl_FragCoord.xy), 0).r;
    if ((dst_attr & 0x3Fu) == poly_id) discard;
  }

  uint blendmode = (poly_attr >> 4u) & 3u;
  uint polyalpha = (poly_attr >> 16u) & 0x1Fu;
  bool wireframe = (poly_flags & 2u) != 0u;

  vec3 vc = clamp(vColor, 0.0, 63.0);
  if (u.tex_filter == 0u) vc = floor(vc);
  float vr_orig = vc.r;

  if (blendmode == 2u) {
    if ((u.disp_cnt & (1u << 1u)) != 0u) {
      vc = vec3(vc.r);
    } else {
      uint toon = read_toon(clamp(uint(vc.r) >> 1u, 0u, 31u));
      vc = vec3(float(c5to6(toon & 0x1Fu)), float(c5to6((toon >> 5u) & 0x1Fu)), float(c5to6((toon >> 10u) & 0x1Fu)));
    }
  }

  uint tex_fmt = ((u.disp_cnt & 1u) != 0u) ? ((poly_tex_param >> 26u) & 7u) : 0u;
  vec3 rgb;
  float a;
  if (tex_fmt != 0u) {
    vec4 tex = sample_texture(poly_tex_param, poly_tex_pal, tex_fmt, vTexCoord);
    if ((blendmode & 1u) != 0u) {
      if (tex.a <= 0.001) rgb = vc;
      else if (tex.a >= 30.999) rgb = tex.rgb;
      else rgb = floor((tex.rgb * tex.a + vc * (31.0 - tex.a)) / 32.0);
      a = float(polyalpha);
    } else {
      rgb = clamp(floor(((tex.rgb + 1.0) * (vc + 1.0) - 1.0) / 64.0), 0.0, 63.0);
      a = clamp(floor(((tex.a + 1.0) * (float(polyalpha) + 1.0) - 1.0) / 32.0), 0.0, 31.0);
    }
  } else {
    rgb = vc;
    a = float(polyalpha);
  }

  if (blendmode == 2u && (u.disp_cnt & (1u << 1u)) != 0u) {
    uint toon = read_toon(clamp(uint(vr_orig) >> 1u, 0u, 31u));
    vec3 hl = vec3(float(c5to6(toon & 0x1Fu)), float(c5to6((toon >> 5u) & 0x1Fu)), float(c5to6((toon >> 10u) & 0x1Fu)));
    rgb = min(rgb + hl, vec3(63.0));
  }
  if (wireframe) a = 31.0;

  uint a_int = uint(clamp(floor(a + 0.001), 0.0, 31.0));
  if (a_int == 0u) discard;
  if ((u.disp_cnt & (1u << 2u)) != 0u && a_int <= u.alpha_ref) discard;

  outColor = vec4(clamp(rgb, 0.0, 63.0) / 63.0, float(a_int) / 31.0);
  uint fog_bit = ((poly_attr & (1u << 15u)) != 0u) ? (1u << 6u) : 0u;
  uint opaque_bit = (u_pass_mode == 0u) ? (1u << 7u) : 0u;
  outAttr = poly_id | fog_bit | opaque_bit | (1u << 8u);
}
`;

const GLSL_POST_3D_FS = `#version 300 es
precision highp float;
precision highp int;
precision highp usampler2D;

in vec2 vUv;
out vec4 outColor;

${GLSL_UNIFORMS_BLOCK}
uniform sampler2D u_color_tex;
uniform usampler2D u_attr_tex;
uniform sampler2D u_depth_tex;

uint read_edge(uint idx) { return read_uvec4(u.edge_table[idx >> 2u], idx & 3u); }
uint read_fog(uint idx) { return read_uvec4(u.fog_table[idx >> 2u], idx & 3u); }

void main() {
  ivec2 coord = ivec2(gl_FragCoord.xy);
  ivec2 dims = textureSize(u_color_tex, 0);
  vec4 col = texelFetch(u_color_tex, coord, 0);
  uint attr = texelFetch(u_attr_tex, coord, 0).r;
  float depth_f = texelFetch(u_depth_tex, coord, 0).r;

  if ((u.disp_cnt & (1u << 5u)) != 0u && (attr & (1u << 7u)) != 0u) {
    uint poly_id = attr & 0x3Fu;
    int step_px = int(max(u.scale, 1u));
    ivec2 c_l = clamp(coord + ivec2(-step_px, 0), ivec2(0), dims - 1);
    ivec2 c_r = clamp(coord + ivec2( step_px, 0), ivec2(0), dims - 1);
    ivec2 c_u = clamp(coord + ivec2(0, -step_px), ivec2(0), dims - 1);
    ivec2 c_d = clamp(coord + ivec2(0,  step_px), ivec2(0), dims - 1);
    bool is_edge = false;
    if ((texelFetch(u_attr_tex, c_l, 0).r & 0x3Fu) != poly_id && depth_f < texelFetch(u_depth_tex, c_l, 0).r) is_edge = true;
    if ((texelFetch(u_attr_tex, c_r, 0).r & 0x3Fu) != poly_id && depth_f < texelFetch(u_depth_tex, c_r, 0).r) is_edge = true;
    if ((texelFetch(u_attr_tex, c_u, 0).r & 0x3Fu) != poly_id && depth_f < texelFetch(u_depth_tex, c_u, 0).r) is_edge = true;
    if ((texelFetch(u_attr_tex, c_d, 0).r & 0x3Fu) != poly_id && depth_f < texelFetch(u_depth_tex, c_d, 0).r) is_edge = true;
    if (is_edge) {
      uint ec = read_edge(poly_id >> 3u);
      col.rgb = vec3(float(c5to6(ec & 0x1Fu)), float(c5to6((ec >> 5u) & 0x1Fu)), float(c5to6((ec >> 10u) & 0x1Fu))) / 63.0;
    }
  }

  if ((u.disp_cnt & (1u << 7u)) != 0u && (attr & (1u << 6u)) != 0u) {
    uint z = uint(clamp(depth_f * 16777216.0, 0.0, 16777215.0));
    uint density_id = 0u;
    uint density_frac = 0u;
    if (z >= u.fog_offset) {
      uint dz = ((z - u.fog_offset) >> 2u) << u.fog_shift;
      uint id = dz >> 17u;
      if (id >= 32u) { density_id = 32u; density_frac = 0u; }
      else { density_id = id; density_frac = dz & 0x1FFFFu; }
    }
    uint d0 = read_fog(density_id);
    uint d1 = read_fog(density_id + 1u);
    uint density = (d0 * (0x20000u - density_frac) + d1 * density_frac) >> 17u;
    if (density >= 127u) density = 128u;
    float f = float(density) / 128.0;
    vec3 fog_rgb = vec3(float(c5to6(u.fog_color & 0x1Fu)), float(c5to6((u.fog_color >> 5u) & 0x1Fu)), float(c5to6((u.fog_color >> 10u) & 0x1Fu))) / 63.0;
    float fog_a = float((u.fog_color >> 16u) & 0x1Fu) / 31.0;
    if ((u.disp_cnt & (1u << 6u)) == 0u) col.rgb = mix(col.rgb, fog_rgb, f);
    col.a = mix(col.a, fog_a, f);
  }
  outColor = col;
}
`;

const GLSL_COMPOSITE_2D_FS = `#version 300 es
precision highp float;
precision highp int;
precision highp usampler2D;

in vec2 vUv;
layout(location = 0) out vec4 outTop;
layout(location = 1) out vec4 outBot;
layout(location = 2) out vec4 outCap;

uniform uint u_scale;
uniform uint u_valid_cap_mask;
uniform uint u_cap_dst_bank;
uniform uint u_cap_flags;

uniform usampler2D u_eng_a_no3d;   // 256x192 R32UI
uniform usampler2D u_eng_a_3dinfo; // 256x192 R32UI
uniform usampler2D u_eng_b;        // 256x192 R32UI
uniform usampler2D u_scanlines;    // 2x192 RGBA32UI
uniform sampler2D u_post3d;
uniform sampler2D u_cap0;
uniform sampler2D u_cap1;
uniform sampler2D u_cap2;
uniform sampler2D u_cap3;

uvec3 unpack_rgb18(uint v) { return uvec3(v & 0x3Fu, (v >> 8u) & 0x3Fu, (v >> 16u) & 0x3Fu); }
uvec3 color_blend4(uvec3 c1, uvec3 c2, uint eva, uint evb) { return min((c1 * eva + c2 * evb + uvec3(8u)) >> 4u, uvec3(63u)); }
uvec3 color_blend5(uvec3 c1, uvec3 c2, uint a5) {
  uint eva = a5 + 1u;
  if (eva >= 32u) return c1;
  return min((c1 * eva + c2 * (32u - eva) + uvec3(16u)) >> 5u, uvec3(63u));
}
uvec3 color_bright_up(uvec3 c, uint factor, uint bias) { return c + (((uvec3(63u) - c) * factor + uvec3(bias)) >> 4u); }
uvec3 color_bright_down(uvec3 c, uint factor, uint bias) { return c - ((c * factor + uvec3(bias)) >> 4u); }
uvec3 apply_master_brightness(uint regval, uvec3 c) {
  uint mode = regval >> 14u;
  uint factor = min(regval & 0x1Fu, 16u);
  if (factor == 0u) return c;
  if (mode == 1u) return color_bright_up(c, factor, 0u);
  if (mode == 2u) return color_bright_down(c, factor, 15u);
  return c;
}
vec4 rgb18_to_rgba8(uvec3 c6) {
  uvec3 c8 = (c6 << 2u) | (c6 >> 4u);
  return vec4(vec3(c8) / 255.0, 1.0);
}
vec4 fetch_capture(uint bank, ivec2 p) {
  if (bank == 0u) return texelFetch(u_cap0, p, 0);
  if (bank == 1u) return texelFetch(u_cap1, p, 0);
  if (bank == 2u) return texelFetch(u_cap2, p, 0);
  return texelFetch(u_cap3, p, 0);
}

void main() {
  int s = int(max(u_scale, 1u));
  ivec2 hi = ivec2(gl_FragCoord.xy);
  int w_hi = 256 * s;
  ivec2 ds = hi / s;

  uvec4 m0 = texelFetch(u_scanlines, ivec2(0, ds.y), 0);
  uvec4 m1 = texelFetch(u_scanlines, ivec2(1, ds.y), 0);
  int bg0_hofs = int(m0.x);
  uint blend_cnt = m0.y;
  uint eva_evb_evy = m0.z;
  uint master_bright_a = m0.w;
  uint master_bright_b = m1.x;
  uint disp_flags = m1.y;
  uint cap_b_offset = m1.z;

  vec4 raw3d = vec4(0.0);
  if (bg0_hofs != -2147483648) {
    int sx_hi = hi.x + bg0_hofs * s;
    if (sx_hi >= 0 && sx_hi < w_hi) raw3d = texelFetch(u_post3d, ivec2(sx_hi, hi.y), 0);
  }
  uvec3 rgb3d = uvec3(clamp(round(raw3d.rgb * 63.0), 0.0, 63.0));
  uint a3d = uint(clamp(round(raw3d.a * 31.0), 0.0, 31.0));

  uint no3d_word = texelFetch(u_eng_a_no3d, ds, 0).r;
  uint info_word = texelFetch(u_eng_a_3dinfo, ds, 0).r;
  uint mode = (info_word >> 24u) & 3u;
  uvec3 comp_a;

  uint lcdc_bank_a = (disp_flags >> 8u) & 0xFu;
  if (lcdc_bank_a < 4u && ((u_valid_cap_mask & (1u << lcdc_bank_a)) != 0u)) {
    vec4 cap_c = fetch_capture(lcdc_bank_a, hi);
    comp_a = uvec3(clamp(round(cap_c.rgb * 63.0), 0.0, 63.0));
  } else if (mode == 0u || a3d == 0u) {
    comp_a = unpack_rgb18(no3d_word);
  } else if (mode == 1u) {
    uvec3 under = unpack_rgb18(info_word);
    if ((info_word & (1u << 26u)) != 0u) {
      comp_a = color_blend5(rgb3d, under, a3d);
    } else if ((info_word & (1u << 27u)) != 0u) {
      uint effect = (blend_cnt >> 6u) & 3u;
      uint evy = (eva_evb_evy >> 16u) & 0x1Fu;
      if (effect == 2u) comp_a = color_bright_up(rgb3d, evy, 8u);
      else if (effect == 3u) comp_a = color_bright_down(rgb3d, evy, 7u);
      else comp_a = rgb3d;
    } else {
      comp_a = rgb3d;
    }
  } else if (mode == 2u) {
    comp_a = color_blend4(unpack_rgb18(info_word), rgb3d, eva_evb_evy & 0x1Fu, (eva_evb_evy >> 8u) & 0x1Fu);
  } else {
    uint eva = (info_word >> 26u) & 0x1Fu;
    uint evb = (eva <= 16u) ? (16u - eva) : 0u;
    comp_a = color_blend4(unpack_rgb18(info_word), rgb3d, eva, evb);
  }

  uint b_word = texelFetch(u_eng_b, ds, 0).r;
  uvec3 comp_b = unpack_rgb18(b_word);
  uint cap_bank_b = (disp_flags >> 12u) & 0xFu;
  if ((b_word & (1u << 24u)) != 0u && cap_bank_b < 4u && cap_b_offset == 0u && ((u_valid_cap_mask & (1u << cap_bank_b)) != 0u)) {
    vec4 cap_c = fetch_capture(cap_bank_b, hi);
    if (cap_c.a > 0.01) comp_b = uvec3(clamp(round(cap_c.rgb * 63.0), 0.0, 63.0));
  }

  vec4 final_a = rgb18_to_rgba8(apply_master_brightness(master_bright_a, comp_a));
  vec4 final_b = rgb18_to_rgba8(apply_master_brightness(master_bright_b, comp_b));

  if ((disp_flags & 2u) != 0u) {
    outTop = final_a;
    outBot = final_b;
  } else {
    outTop = final_b;
    outBot = final_a;
  }

  vec4 cap_out = vec4(0.0);
  if (u_cap_dst_bank < 4u) {
    bool src_a_is_3d = (u_cap_flags & 1u) != 0u;
    uint cap_mode = (u_cap_flags >> 1u) & 3u;
    vec4 src_a = src_a_is_3d
      ? vec4(vec3(rgb3d) / 63.0, (a3d > 0u) ? 1.0 : 0.0)
      : vec4(vec3(comp_a) / 63.0, 1.0);
    cap_out = src_a;
    if (cap_mode >= 2u) {
      uint eva = (u_cap_flags >> 8u) & 0x1Fu;
      uint evb = (u_cap_flags >> 16u) & 0x1Fu;
      uint src_b_bank = (u_cap_flags >> 24u) & 0xFu;
      vec4 src_b = vec4(0.0);
      if (src_b_bank < 4u && ((u_valid_cap_mask & (1u << src_b_bank)) != 0u)) {
        src_b = fetch_capture(src_b_bank, hi);
      }
      vec3 blended = clamp(src_a.rgb * src_a.a * (float(eva) / 16.0) + src_b.rgb * src_b.a * (float(evb) / 16.0), 0.0, 1.0);
      float out_a = ((eva > 0u && src_a.a > 0.01) || (evb > 0u && src_b.a > 0.01)) ? 1.0 : 0.0;
      cap_out = vec4(blended, out_a);
    }
  }
  outCap = cap_out;
}
`;

const GLSL_PRESENT_FS = `#version 300 es
precision highp float;
precision highp int;

in vec2 vUv;
out vec4 outColor;

uniform uint u_out_w;
uniform uint u_out_h;
uniform uint u_fxaa;
uniform uint u_num_rects;
uniform uint u_rotation;
uniform ivec4 u_rects[3];
uniform uvec4 u_screens;
uniform sampler2D u_top_tex;
uniform sampler2D u_bot_tex;

float luma(vec3 rgb) { return dot(rgb, vec3(0.299, 0.587, 0.114)); }

vec3 sample_screen(uint which, vec2 uv) {
  return (which == 0u) ? texture(u_top_tex, uv).rgb : texture(u_bot_tex, uv).rgb;
}

vec3 sample_fxaa(uint which, vec2 uv, vec2 rcp) {
  vec3 m  = sample_screen(which, uv);
  vec3 nw = sample_screen(which, uv + vec2(-1.0, -1.0) * rcp);
  vec3 ne = sample_screen(which, uv + vec2( 1.0, -1.0) * rcp);
  vec3 sw = sample_screen(which, uv + vec2(-1.0,  1.0) * rcp);
  vec3 se = sample_screen(which, uv + vec2( 1.0,  1.0) * rcp);
  float lm = luma(m), lnw = luma(nw), lne = luma(ne), lsw = luma(sw), lse = luma(se);
  float lmin = min(lm, min(min(lnw, lne), min(lsw, lse)));
  float lmax = max(lm, max(max(lnw, lne), max(lsw, lse)));
  if (lmax - lmin < max(0.0312, lmax * 0.125)) return m;
  vec2 dir = vec2(-((lnw + lne) - (lsw + lse)), ((lnw + lsw) - (lne + lse)));
  float dr = max((lnw + lne + lsw + lse) * (0.25 * 0.125), 1.0 / 128.0);
  dir = clamp(dir * (1.0 / (min(abs(dir.x), abs(dir.y)) + dr)), vec2(-8.0), vec2(8.0)) * rcp;
  vec3 a = 0.5 * (sample_screen(which, uv + dir * (1.0 / 3.0 - 0.5)) + sample_screen(which, uv + dir * (2.0 / 3.0 - 0.5)));
  vec3 b = a * 0.5 + 0.25 * (sample_screen(which, uv + dir * -0.5) + sample_screen(which, uv + dir * 0.5));
  float lb = luma(b);
  return (lb < lmin || lb > lmax) ? a : b;
}

void main() {
  // Flip canvas Y so gy=0 is top of screen (matching top-down DS FBO rows).
  uint gx = uint(gl_FragCoord.x);
  uint gy = u_out_h - 1u - uint(gl_FragCoord.y);
  int px, py;
  if (u_rotation == 1u) { px = int(gy); py = int(u_out_w - 1u - gx); }
  else if (u_rotation == 2u) { px = int(u_out_w - 1u - gx); py = int(u_out_h - 1u - gy); }
  else if (u_rotation == 3u) { px = int(u_out_h - 1u - gy); py = int(gx); }
  else { px = int(gx); py = int(gy); }

  for (uint i = 0u; i < 3u; i++) {
    if (i >= u_num_rects) break;
    ivec4 r = u_rects[i];
    if (px >= r.x && px < r.x + r.z && py >= r.y && py < r.y + r.w) {
      vec2 uv = (vec2(float(px - r.x), float(py - r.y)) + vec2(0.5)) / vec2(float(r.z), float(r.w));
      uint which = (i == 0u) ? u_screens.x : ((i == 1u) ? u_screens.y : u_screens.z);
      if (u_fxaa != 0u) {
        vec2 dims = vec2(textureSize(u_top_tex, 0));
        outColor = vec4(sample_fxaa(which, uv, vec2(1.0) / dims), 1.0);
      } else {
        outColor = vec4(sample_screen(which, uv), 1.0);
      }
      return;
    }
  }
  outColor = vec4(0.0, 0.0, 0.0, 1.0);
}
`;

class WebGl2DsRenderer {
  constructor({ canvas, gl }) {
    this._canvas = canvas;
    this._gl = gl;
    this._maxScale = Math.max(1, Math.min(8, Math.floor(gl.getParameter(gl.MAX_TEXTURE_SIZE) / DS_WIDTH)));
    this._scale = 0;

    this._progClear = compileGlProgram(gl, GLSL_FS_TRI_VS, GLSL_CLEAR_3D_FS);
    this._progShadowClear = compileGlProgram(gl, GLSL_FS_TRI_VS, GLSL_SHADOW_CLEAR_FS);
    this._progPoly = compileGlProgram(gl, GLSL_POLY_3D_VS, GLSL_POLY_3D_FS);
    this._progPost = compileGlProgram(gl, GLSL_FS_TRI_VS, GLSL_POST_3D_FS);
    this._progComp = compileGlProgram(gl, GLSL_FS_TRI_VS, GLSL_COMPOSITE_2D_FS);
    this._progPresent = compileGlProgram(gl, GLSL_FS_TRI_VS, GLSL_PRESENT_FS);

    // Bind Uniforms3d UBO block to binding 0 on all 3D programs.
    for (const prog of [this._progClear, this._progPoly, this._progPost]) {
      const bi = gl.getUniformBlockIndex(prog, "Uniforms3d");
      if (bi !== gl.INVALID_INDEX) gl.uniformBlockBinding(prog, bi, 0);
    }

    this._u3dUbo = gl.createBuffer();
    gl.bindBuffer(gl.UNIFORM_BUFFER, this._u3dUbo);
    gl.bufferData(gl.UNIFORM_BUFFER, DS3D_UNIFORMS_BYTES, gl.DYNAMIC_DRAW);
    gl.bindBufferBase(gl.UNIFORM_BUFFER, 0, this._u3dUbo);

    // Shadow CPU mirrors for Tex VRAM & Tex Pal so 512-byte dirty spans map cleanly to R32UI rows.
    this._texVramCpu = new Uint8Array(TEX_VRAM_BYTES);
    this._texVramU32 = new Uint32Array(this._texVramCpu.buffer);
    this._texPalCpu = new Uint8Array(TEX_PAL_BYTES);
    this._texPalU32 = new Uint32Array(this._texPalCpu.buffer);
    this._polysCpu = new Uint32Array(2048 * 4);

    const makeR32Tex = (w, h, internalFmt = gl.R32UI, fmt = gl.RED_INTEGER) => {
      const t = gl.createTexture();
      gl.bindTexture(gl.TEXTURE_2D, t);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
      gl.texImage2D(gl.TEXTURE_2D, 0, internalFmt, w, h, 0, fmt, gl.UNSIGNED_INT, null);
      return t;
    };

    this._texVramTex = makeR32Tex(512, 256);
    this._texPalTex = makeR32Tex(256, 128);
    this._polysTex = makeR32Tex(256, 8, gl.RGBA32UI, gl.RGBA_INTEGER);
    this._dummyAttrTex = makeR32Tex(1, 1);
    this._engANo3dTex = makeR32Tex(DS_WIDTH, DS_HEIGHT);
    this._engA3dInfoTex = makeR32Tex(DS_WIDTH, DS_HEIGHT);
    this._engBTex = makeR32Tex(DS_WIDTH, DS_HEIGHT);
    this._scanlinesTex = makeR32Tex(2, DS_HEIGHT, gl.RGBA32UI, gl.RGBA_INTEGER);

    // Geometry VAO/VBO/IBO
    this._emptyVao = gl.createVertexArray();
    this._polyVao = gl.createVertexArray();
    this._vbo = gl.createBuffer();
    this._ibo = gl.createBuffer();
    gl.bindVertexArray(this._polyVao);
    gl.bindBuffer(gl.ARRAY_BUFFER, this._vbo);
    gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, this._ibo);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribIPointer(0, 2, gl.INT, DS3D_VERTEX_BYTES, 0);
    gl.enableVertexAttribArray(1);
    gl.vertexAttribIPointer(1, 1, gl.INT, DS3D_VERTEX_BYTES, 8);
    gl.enableVertexAttribArray(2);
    gl.vertexAttribPointer(2, 1, gl.FLOAT, false, DS3D_VERTEX_BYTES, 12);
    gl.enableVertexAttribArray(3);
    gl.vertexAttribIPointer(3, 4, gl.UNSIGNED_SHORT, DS3D_VERTEX_BYTES, 16);
    gl.enableVertexAttribArray(4);
    gl.vertexAttribIPointer(4, 2, gl.SHORT, DS3D_VERTEX_BYTES, 24);
    gl.bindVertexArray(null);

    // Cache uniform locations
    gl.useProgram(this._progClear);
    gl.uniform1i(gl.getUniformLocation(this._progClear, "u_tex_vram"), 0);

    gl.useProgram(this._progPoly);
    gl.uniform1i(gl.getUniformLocation(this._progPoly, "u_tex_vram"), 0);
    gl.uniform1i(gl.getUniformLocation(this._progPoly, "u_tex_pal"), 1);
    gl.uniform1i(gl.getUniformLocation(this._progPoly, "u_polys"), 2);
    gl.uniform1i(gl.getUniformLocation(this._progPoly, "u_opaque_attr"), 3);
    this._locPolyPassMode = gl.getUniformLocation(this._progPoly, "u_pass_mode");

    gl.useProgram(this._progPost);
    gl.uniform1i(gl.getUniformLocation(this._progPost, "u_color_tex"), 0);
    gl.uniform1i(gl.getUniformLocation(this._progPost, "u_attr_tex"), 1);
    gl.uniform1i(gl.getUniformLocation(this._progPost, "u_depth_tex"), 2);

    gl.useProgram(this._progComp);
    gl.uniform1i(gl.getUniformLocation(this._progComp, "u_eng_a_no3d"), 0);
    gl.uniform1i(gl.getUniformLocation(this._progComp, "u_eng_a_3dinfo"), 1);
    gl.uniform1i(gl.getUniformLocation(this._progComp, "u_eng_b"), 2);
    gl.uniform1i(gl.getUniformLocation(this._progComp, "u_scanlines"), 3);
    gl.uniform1i(gl.getUniformLocation(this._progComp, "u_post3d"), 4);
    gl.uniform1i(gl.getUniformLocation(this._progComp, "u_cap0"), 5);
    gl.uniform1i(gl.getUniformLocation(this._progComp, "u_cap1"), 6);
    gl.uniform1i(gl.getUniformLocation(this._progComp, "u_cap2"), 7);
    gl.uniform1i(gl.getUniformLocation(this._progComp, "u_cap3"), 8);
    this._locCompScale = gl.getUniformLocation(this._progComp, "u_scale");
    this._locCompValidCap = gl.getUniformLocation(this._progComp, "u_valid_cap_mask");
    this._locCompDstBank = gl.getUniformLocation(this._progComp, "u_cap_dst_bank");
    this._locCompCapFlags = gl.getUniformLocation(this._progComp, "u_cap_flags");

    gl.useProgram(this._progPresent);
    gl.uniform1i(gl.getUniformLocation(this._progPresent, "u_top_tex"), 0);
    gl.uniform1i(gl.getUniformLocation(this._progPresent, "u_bot_tex"), 1);
    this._locPresOutW = gl.getUniformLocation(this._progPresent, "u_out_w");
    this._locPresOutH = gl.getUniformLocation(this._progPresent, "u_out_h");
    this._locPresFxaa = gl.getUniformLocation(this._progPresent, "u_fxaa");
    this._locPresNumRects = gl.getUniformLocation(this._progPresent, "u_num_rects");
    this._locPresRot = gl.getUniformLocation(this._progPresent, "u_rotation");
    this._locPresRects = gl.getUniformLocation(this._progPresent, "u_rects");
    this._locPresScreens = gl.getUniformLocation(this._progPresent, "u_screens");
    this._rectsFlat = new Int32Array(12);

    this._fboPass1 = gl.createFramebuffer();
    this._fboPass2 = gl.createFramebuffer();
    this._fboPost = gl.createFramebuffer();
    this._fboComp = gl.createFramebuffer();
    this._fboCopyDst = gl.createFramebuffer();
    this._captureBanks = [null, null, null, null];
    this._ensureScale(2);
  }

  _ensureScale(scale) {
    const gl = this._gl;
    const clamped = Math.max(1, Math.min(this._maxScale, scale));
    if (this._scale === clamped) return;

    for (const t of [this._color3dTex, this._attr3dTex, this._depth3dTex, this._post3dTex, this._topTex, this._botTex, this._capOutTex, ...this._captureBanks]) {
      if (t) gl.deleteTexture(t);
    }

    this._scale = clamped;
    const w = DS_WIDTH * clamped;
    const h = DS_HEIGHT * clamped;

    const makeRgba = (filter = gl.NEAREST) => {
      const t = gl.createTexture();
      gl.bindTexture(gl.TEXTURE_2D, t);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, filter);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, filter);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, w, h, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
      return t;
    };

    this._color3dTex = makeRgba(gl.NEAREST);
    this._attr3dTex = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, this._attr3dTex);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.R32UI, w, h, 0, gl.RED_INTEGER, gl.UNSIGNED_INT, null);

    this._depth3dTex = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, this._depth3dTex);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.DEPTH24_STENCIL8, w, h, 0, gl.DEPTH_STENCIL, gl.UNSIGNED_INT_24_8, null);

    this._post3dTex = makeRgba(gl.NEAREST);
    this._topTex = makeRgba(gl.LINEAR);
    this._botTex = makeRgba(gl.LINEAR);
    this._capOutTex = makeRgba(gl.NEAREST);
    for (let i = 0; i < 4; i++) this._captureBanks[i] = makeRgba(gl.NEAREST);

    gl.bindFramebuffer(gl.FRAMEBUFFER, this._fboPass1);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, this._color3dTex, 0);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT1, gl.TEXTURE_2D, this._attr3dTex, 0);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.DEPTH_STENCIL_ATTACHMENT, gl.TEXTURE_2D, this._depth3dTex, 0);
    gl.drawBuffers([gl.COLOR_ATTACHMENT0, gl.COLOR_ATTACHMENT1]);

    gl.bindFramebuffer(gl.FRAMEBUFFER, this._fboPass2);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, this._color3dTex, 0);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.DEPTH_STENCIL_ATTACHMENT, gl.TEXTURE_2D, this._depth3dTex, 0);
    gl.drawBuffers([gl.COLOR_ATTACHMENT0]);

    gl.bindFramebuffer(gl.FRAMEBUFFER, this._fboPost);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, this._post3dTex, 0);
    gl.drawBuffers([gl.COLOR_ATTACHMENT0]);

    gl.bindFramebuffer(gl.FRAMEBUFFER, this._fboComp);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, this._topTex, 0);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT1, gl.TEXTURE_2D, this._botTex, 0);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT2, gl.TEXTURE_2D, this._capOutTex, 0);
    gl.drawBuffers([gl.COLOR_ATTACHMENT0, gl.COLOR_ATTACHMENT1, gl.COLOR_ATTACHMENT2]);

    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
  }

  _uploadSpanRows(tex, cpuBytes, cpuU32, rowWidthU32, spans) {
    const gl = this._gl;
    if (!spans.length) return;
    gl.bindTexture(gl.TEXTURE_2D, tex);
    const rowBytes = rowWidthU32 * 4;
    for (const span of spans) {
      cpuBytes.set(span.bytes, span.offset);
      const y0 = Math.floor(span.offset / rowBytes);
      const y1 = Math.ceil((span.offset + span.bytes.byteLength) / rowBytes);
      const rows = y1 - y0;
      const slice = cpuU32.subarray(y0 * rowWidthU32, y1 * rowWidthU32);
      gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, y0, rowWidthU32, rows, gl.RED_INTEGER, gl.UNSIGNED_INT, slice);
    }
  }

  resize() {}

  present(packet) {
    const gl = this._gl;
    const p = parseDs3dPacket(packet.bytes);
    this._ensureScale(p.scale);
    const s = this._scale;
    const w3d = DS_WIDTH * s;
    const h3d = DS_HEIGHT * s;

    gl.disable(gl.SCISSOR_TEST);
    gl.disable(gl.CULL_FACE);

    if (p.has3d) {
      gl.bindBuffer(gl.UNIFORM_BUFFER, this._u3dUbo);
      gl.bufferSubData(gl.UNIFORM_BUFFER, 0, p.uniforms3d);

      this._uploadSpanRows(this._texVramTex, this._texVramCpu, this._texVramU32, 512, p.texSpans);
      this._uploadSpanRows(this._texPalTex, this._texPalCpu, this._texPalU32, 256, p.palSpans);

      if (p.polyCount > 0) {
        const polyU32 = new Uint32Array(p.polygons.buffer, p.polygons.byteOffset, p.polyCount * 4);
        this._polysCpu.set(polyU32, 0);
        const rows = Math.ceil(p.polyCount / 256);
        gl.bindTexture(gl.TEXTURE_2D, this._polysTex);
        gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, 256, rows, gl.RGBA_INTEGER, gl.UNSIGNED_INT, this._polysCpu.subarray(0, rows * 256 * 4));
      }
      if (p.vertices.byteLength > 0) {
        gl.bindBuffer(gl.ARRAY_BUFFER, this._vbo);
        gl.bufferData(gl.ARRAY_BUFFER, p.vertices, gl.STREAM_DRAW);
      }
      if (p.indices.byteLength > 0) {
        gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, this._ibo);
        gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, p.indices, gl.STREAM_DRAW);
      }

      // ---- Pass 1: Clear + Opaque ----
      gl.bindFramebuffer(gl.FRAMEBUFFER, this._fboPass1);
      gl.viewport(0, 0, w3d, h3d);
      gl.disable(gl.BLEND);
      gl.colorMask(true, true, true, true);
      gl.enable(gl.DEPTH_TEST);
      gl.depthMask(true);
      gl.depthFunc(gl.ALWAYS);
      gl.enable(gl.STENCIL_TEST);
      gl.stencilMask(0xff);
      gl.stencilFunc(gl.ALWAYS, p.clearStencil, 0xff);
      gl.stencilOp(gl.REPLACE, gl.REPLACE, gl.REPLACE);

      gl.useProgram(this._progClear);
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, this._texVramTex);
      gl.bindVertexArray(this._emptyVao);
      gl.drawArrays(gl.TRIANGLES, 0, 3);

      if (p.opaqueBatchCount > 0) {
        gl.useProgram(this._progPoly);
        gl.uniform1ui(this._locPolyPassMode, 0);
        gl.activeTexture(gl.TEXTURE0);
        gl.bindTexture(gl.TEXTURE_2D, this._texVramTex);
        gl.activeTexture(gl.TEXTURE1);
        gl.bindTexture(gl.TEXTURE_2D, this._texPalTex);
        gl.activeTexture(gl.TEXTURE2);
        gl.bindTexture(gl.TEXTURE_2D, this._polysTex);
        gl.activeTexture(gl.TEXTURE3);
        gl.bindTexture(gl.TEXTURE_2D, this._dummyAttrTex);

        gl.stencilMask(0x80);
        gl.stencilFunc(gl.ALWAYS, 0x80, 0x00);
        gl.stencilOp(gl.KEEP, gl.KEEP, gl.REPLACE);

        gl.bindVertexArray(this._polyVao);
        for (let i = 0; i < p.opaqueBatchCount; i++) {
          const b = i * 4;
          const firstIdx = p.opaqueBatches[b];
          const idxCount = p.opaqueBatches[b + 1];
          const pf = p.opaqueBatches[b + 2];
          const isLine = (pf & (1 << 4)) !== 0;
          const depthEq = (pf & (1 << 5)) !== 0;
          gl.depthFunc(depthEq ? gl.LEQUAL : gl.LESS);
          gl.drawElements(isLine ? gl.LINES : gl.TRIANGLES, idxCount, gl.UNSIGNED_INT, firstIdx * 4);
        }
      }

      // ---- Pass 2: Shadow + Translucent ----
      if (p.pass2BatchCount > 0) {
        const alphaBlendOn = (p.dispCnt3d & (1 << 3)) !== 0;
        gl.bindFramebuffer(gl.FRAMEBUFFER, this._fboPass2);
        gl.viewport(0, 0, w3d, h3d);
        gl.blendFuncSeparate(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA, gl.ONE, gl.ONE);
        gl.blendEquationSeparate(gl.FUNC_ADD, gl.MAX);

        gl.activeTexture(gl.TEXTURE0);
        gl.bindTexture(gl.TEXTURE_2D, this._texVramTex);
        gl.activeTexture(gl.TEXTURE1);
        gl.bindTexture(gl.TEXTURE_2D, this._texPalTex);
        gl.activeTexture(gl.TEXTURE2);
        gl.bindTexture(gl.TEXTURE_2D, this._polysTex);
        gl.activeTexture(gl.TEXTURE3);
        gl.bindTexture(gl.TEXTURE_2D, this._attr3dTex);

        for (let i = 0; i < p.pass2BatchCount; i++) {
          const b = i * 4;
          const firstIdx = p.pass2Batches[b];
          const idxCount = p.pass2Batches[b + 1];
          const pf = p.pass2Batches[b + 2];
          const kind = pf & 0xf;
          const isLine = (pf & (1 << 4)) !== 0;
          const depthEq = (pf & (1 << 5)) !== 0;
          const depthWr = (pf & (1 << 6)) !== 0;
          const clearSh = (pf & (1 << 7)) !== 0;
          const polyId = (pf >>> 8) & 0x3f;
          const prim = isLine ? gl.LINES : gl.TRIANGLES;

          if (kind === BATCH_SHADOW_MASK) {
            if (clearSh) {
              gl.disable(gl.DEPTH_TEST);
              gl.depthMask(false);
              gl.disable(gl.BLEND);
              gl.colorMask(false, false, false, false);
              gl.stencilMask(0x40);
              gl.stencilFunc(gl.ALWAYS, 0, 0x00);
              gl.stencilOp(gl.ZERO, gl.ZERO, gl.ZERO);
              gl.useProgram(this._progShadowClear);
              gl.bindVertexArray(this._emptyVao);
              gl.drawArrays(gl.TRIANGLES, 0, 3);
              gl.enable(gl.DEPTH_TEST);
            }
            gl.useProgram(this._progPoly);
            gl.uniform1ui(this._locPolyPassMode, 1);
            gl.disable(gl.BLEND);
            gl.colorMask(false, false, false, false);
            gl.depthMask(false);
            gl.depthFunc(gl.LESS);
            gl.stencilMask(0x40);
            gl.stencilFunc(gl.ALWAYS, 0x40, 0x00);
            gl.stencilOp(gl.KEEP, gl.REPLACE, gl.KEEP);
            gl.bindVertexArray(this._polyVao);
            gl.drawElements(prim, idxCount, gl.UNSIGNED_INT, firstIdx * 4);
          } else if (kind === BATCH_SHADOW_POLY) {
            gl.useProgram(this._progPoly);
            gl.uniform1ui(this._locPolyPassMode, 2);
            gl.enable(gl.BLEND);
            gl.colorMask(true, true, true, true);
            gl.depthMask(false);
            gl.depthFunc(gl.LEQUAL);
            gl.stencilMask(0x40);
            gl.stencilFunc(gl.EQUAL, 0x40, 0x40);
            gl.stencilOp(gl.KEEP, gl.KEEP, gl.ZERO);
            gl.bindVertexArray(this._polyVao);
            gl.drawElements(prim, idxCount, gl.UNSIGNED_INT, firstIdx * 4);
          } else if (kind === BATCH_TRANSLUCENT) {
            gl.useProgram(this._progPoly);
            gl.uniform1ui(this._locPolyPassMode, 3);
            gl.colorMask(true, true, true, true);
            gl.depthMask(depthWr);
            gl.depthFunc(depthEq ? gl.LEQUAL : gl.LESS);
            gl.bindVertexArray(this._polyVao);
            if (alphaBlendOn) {
              if (p.clearHasZeroAlpha) {
                gl.disable(gl.BLEND);
                gl.stencilMask(0xbf);
                gl.stencilFunc(gl.NOTEQUAL, 0x80 | polyId, 0x80);
                gl.stencilOp(gl.KEEP, gl.KEEP, gl.REPLACE);
                gl.drawElements(prim, idxCount, gl.UNSIGNED_INT, firstIdx * 4);
              }
              gl.enable(gl.BLEND);
              gl.stencilMask(0x3f);
              gl.stencilFunc(gl.NOTEQUAL, polyId, 0x3f);
              gl.stencilOp(gl.KEEP, gl.KEEP, gl.REPLACE);
              gl.drawElements(prim, idxCount, gl.UNSIGNED_INT, firstIdx * 4);
            } else {
              gl.disable(gl.BLEND);
              gl.stencilMask(0xbf);
              gl.stencilFunc(gl.NOTEQUAL, 0x80 | polyId, 0x3f);
              gl.stencilOp(gl.KEEP, gl.KEEP, gl.REPLACE);
              gl.drawElements(prim, idxCount, gl.UNSIGNED_INT, firstIdx * 4);
            }
          }
        }
      }

      // ---- Pass 3: Post-3D (Edge Marking + Depth Fog) ----
      gl.disable(gl.DEPTH_TEST);
      gl.disable(gl.STENCIL_TEST);
      gl.disable(gl.BLEND);
      gl.colorMask(true, true, true, true);
      gl.depthMask(false);

      gl.bindFramebuffer(gl.FRAMEBUFFER, this._fboPost);
      gl.viewport(0, 0, w3d, h3d);
      gl.useProgram(this._progPost);
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, this._color3dTex);
      gl.activeTexture(gl.TEXTURE1);
      gl.bindTexture(gl.TEXTURE_2D, this._attr3dTex);
      gl.activeTexture(gl.TEXTURE2);
      gl.bindTexture(gl.TEXTURE_2D, this._depth3dTex);
      gl.bindVertexArray(this._emptyVao);
      gl.drawArrays(gl.TRIANGLES, 0, 3);
    }

    // ---- Pass 4: 2D + 3D Layered Compositor ----
    if (p.has2d) {
      gl.disable(gl.DEPTH_TEST);
      gl.disable(gl.STENCIL_TEST);
      gl.disable(gl.BLEND);
      gl.colorMask(true, true, true, true);

      const u32View = (arr) => new Uint32Array(arr.buffer, arr.byteOffset, arr.byteLength >>> 2);
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, this._engANo3dTex);
      gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, DS_WIDTH, DS_HEIGHT, gl.RED_INTEGER, gl.UNSIGNED_INT, u32View(p.engANo3d));
      gl.activeTexture(gl.TEXTURE1);
      gl.bindTexture(gl.TEXTURE_2D, this._engA3dInfoTex);
      gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, DS_WIDTH, DS_HEIGHT, gl.RED_INTEGER, gl.UNSIGNED_INT, u32View(p.engA3dInfo));
      gl.activeTexture(gl.TEXTURE2);
      gl.bindTexture(gl.TEXTURE_2D, this._engBTex);
      gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, DS_WIDTH, DS_HEIGHT, gl.RED_INTEGER, gl.UNSIGNED_INT, u32View(p.engB));
      gl.activeTexture(gl.TEXTURE3);
      gl.bindTexture(gl.TEXTURE_2D, this._scanlinesTex);
      gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, 2, DS_HEIGHT, gl.RGBA_INTEGER, gl.UNSIGNED_INT, u32View(p.scanlines));
      gl.activeTexture(gl.TEXTURE4);
      gl.bindTexture(gl.TEXTURE_2D, this._post3dTex);
      for (let i = 0; i < 4; i++) {
        gl.activeTexture(gl.TEXTURE5 + i);
        gl.bindTexture(gl.TEXTURE_2D, this._captureBanks[i]);
      }

      gl.bindFramebuffer(gl.FRAMEBUFFER, this._fboComp);
      gl.viewport(0, 0, w3d, h3d);
      gl.useProgram(this._progComp);
      gl.uniform1ui(this._locCompScale, s);
      gl.uniform1ui(this._locCompValidCap, p.resetCaptures ? 0 : p.validCaptureMask);
      gl.uniform1ui(this._locCompDstBank, p.captureDstBank);
      gl.uniform1ui(this._locCompCapFlags, p.captureFlags);
      gl.bindVertexArray(this._emptyVao);
      gl.drawArrays(gl.TRIANGLES, 0, 3);

      if (p.captureDstBank < 4) {
        gl.bindFramebuffer(gl.READ_FRAMEBUFFER, this._fboComp);
        gl.readBuffer(gl.COLOR_ATTACHMENT2);
        gl.bindFramebuffer(gl.DRAW_FRAMEBUFFER, this._fboCopyDst);
        gl.framebufferTexture2D(gl.DRAW_FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, this._captureBanks[p.captureDstBank], 0);
        gl.blitFramebuffer(0, 0, w3d, h3d, 0, 0, w3d, h3d, gl.COLOR_BUFFER_BIT, gl.NEAREST);
        gl.readBuffer(gl.COLOR_ATTACHMENT0);
      }
    }

    // ---- Pass 5: Layout + Rotation + FXAA Present Pass to Canvas ----
    if (this._canvas.width !== p.outW || this._canvas.height !== p.outH) {
      this._canvas.width = p.outW;
      this._canvas.height = p.outH;
    }

    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    gl.viewport(0, 0, p.outW, p.outH);
    gl.useProgram(this._progPresent);
    gl.uniform1ui(this._locPresOutW, p.outW);
    gl.uniform1ui(this._locPresOutH, p.outH);
    gl.uniform1ui(this._locPresFxaa, p.fxaa ? 1 : 0);
    gl.uniform1ui(this._locPresNumRects, p.numRects);
    gl.uniform1ui(this._locPresRot, p.rotation);
    for (let i = 0; i < 3; i++) {
      this._rectsFlat[i * 4 + 0] = p.rects[i][0];
      this._rectsFlat[i * 4 + 1] = p.rects[i][1];
      this._rectsFlat[i * 4 + 2] = p.rects[i][2];
      this._rectsFlat[i * 4 + 3] = p.rects[i][3];
    }
    gl.uniform4iv(this._locPresRects, this._rectsFlat);
    gl.uniform4ui(this._locPresScreens, p.screens[0], p.screens[1], p.screens[2], 0);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, this._topTex);
    gl.activeTexture(gl.TEXTURE1);
    gl.bindTexture(gl.TEXTURE_2D, this._botTex);
    gl.bindVertexArray(this._emptyVao);
    gl.drawArrays(gl.TRIANGLES, 0, 3);

    return {
      outWidth: p.outW,
      outHeight: p.outH,
      scale: s,
      summary: p.has3d ? `${p.polyCount} polys, ${s}x` : `2D ${s}x`,
    };
  }

  destroy() {
    const gl = this._gl;
    for (const p of [this._progClear, this._progShadowClear, this._progPoly, this._progPost, this._progComp, this._progPresent]) {
      if (p) gl.deleteProgram(p);
    }
    for (const b of [this._u3dUbo, this._vbo, this._ibo]) if (b) gl.deleteBuffer(b);
    for (const v of [this._emptyVao, this._polyVao]) if (v) gl.deleteVertexArray(v);
    for (const f of [this._fboPass1, this._fboPass2, this._fboPost, this._fboComp, this._fboCopyDst]) if (f) gl.deleteFramebuffer(f);
    for (const t of [
      this._texVramTex, this._texPalTex, this._polysTex, this._dummyAttrTex,
      this._engANo3dTex, this._engA3dInfoTex, this._engBTex, this._scanlinesTex,
      this._color3dTex, this._attr3dTex, this._depth3dTex, this._post3dTex,
      this._topTex, this._botTex, this._capOutTex, ...this._captureBanks,
    ]) {
      if (t) gl.deleteTexture(t);
    }
  }
}

/**
 * Registers the Nintendo DS `DS3D` hardware GPU renderers with `forge-wasm`'s GPU presenter.
 */
export function register(registerGpuRenderer) {
  registerGpuRenderer("DS3D", {
    webgpu: (ctx) => new WebGpuDsRenderer(ctx),
    webgl2: (ctx) => new WebGl2DsRenderer(ctx),
  });
}
