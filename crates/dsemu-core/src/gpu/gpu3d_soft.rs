//! Nintendo DS 3D software rasterizer and `Gpu3dRenderer` trait.
//!
//! Ported from melonDS `GPU3D_Soft.h` and `GPU3D_Soft.cpp` (GPL-3.0-or-later).
//! The [`Gpu3dRenderer`] trait defines the clean boundary between the 3D
//! Geometry Engine and any pluggable renderer (software, or a future Vulkan
//! backend).

use crate::gpu::gpu3d::{Gpu3d, Polygon};
use crate::gpu::vram::Vram;

const SCANLINE_WIDTH: usize = 258;
const NUM_SCANLINES: usize = 194;
const BUFFER_SIZE: usize = SCANLINE_WIDTH * NUM_SCANLINES;
const FIRST_PIXEL_OFFSET: usize = SCANLINE_WIDTH + 1;

/// Pluggable 3D rendering backend interface.
///
/// The Geometry Engine ([`Gpu3d`]) transforms, lights, clips, culls, and sorts
/// polygons into its double-buffered `vertex_ram` / `polygon_ram`. At VBlank,
/// the GPU invokes [`Gpu3dRenderer::render_frame`], and during active display
/// Engine A requests composited 3D scanlines via [`Gpu3dRenderer::get_line`].
pub trait Gpu3dRenderer {
    /// Resets renderer buffers and state.
    fn reset(&mut self);

    /// Renders the current frame from latched [`Gpu3d`] state and [`Vram`].
    fn render_frame(&mut self, gpu3d: &Gpu3d, vram: &mut Vram);

    /// Waits for any asynchronous rendering work to complete (no-op for synchronous renderers).
    fn finish_rendering(&mut self, gpu3d: &Gpu3d);

    /// Restarts rendering state after a mid-frame abort or state load.
    fn restart_frame(&mut self);

    /// Returns a 256-pixel scanline of 18-bit packed `R|G<<8|B<<16|A<<24` (`A` in `0..=31`).
    fn get_line(&mut self, gpu3d: &Gpu3d, line: usize) -> &[u32; 256];
}

const C5TO6: [u32; 32] = {
    let mut t = [0u32; 32];
    let mut i = 1usize;
    while i < 32 {
        t[i] = ((i as u32) << 1) | 1;
        i += 1;
    }
    t
};

#[derive(Clone, Copy)]
struct TexParams {
    vram_base: u32,
    texpal_base: u32,
    width: i32,
    height: i32,
    width_mask: i32,
    height_mask: i32,
    width_shift: u32,
    fmt: u8,
    alpha0: u8,
    repeat_s: bool,
    flip_s: bool,
    repeat_t: bool,
    flip_t: bool,
}

impl TexParams {
    #[inline(always)]
    fn from_polygon(polygon: &Polygon, tex_enabled: bool) -> Self {
        let texparam = polygon.tex_param;
        let fmt = if tex_enabled { ((texparam >> 26) & 0x7) as u8 } else { 0 };
        let width_shift = 3 + ((texparam >> 20) & 0x7);
        let width = 1i32 << width_shift;
        let height = 8i32 << ((texparam >> 23) & 0x7);
        let texpal_base =
            if fmt == 2 { polygon.tex_palette << 3 } else { polygon.tex_palette << 4 };
        Self {
            vram_base: (texparam & 0xFFFF) << 3,
            texpal_base,
            width,
            height,
            width_mask: width - 1,
            height_mask: height - 1,
            width_shift,
            fmt,
            alpha0: if (texparam & (1 << 29)) != 0 { 0 } else { 31 },
            repeat_s: (texparam & (1 << 16)) != 0,
            flip_s: (texparam & (1 << 18)) != 0,
            repeat_t: (texparam & (1 << 17)) != 0,
            flip_t: (texparam & (1 << 19)) != 0,
        }
    }

    #[inline(always)]
    fn wrap_s(&self, s_in: i16) -> i32 {
        let s = i32::from(s_in >> 4);
        if self.repeat_s {
            if self.flip_s && (s & self.width) != 0 {
                self.width_mask - (s & self.width_mask)
            } else {
                s & self.width_mask
            }
        } else {
            s.clamp(0, self.width_mask)
        }
    }

    #[inline(always)]
    fn wrap_t(&self, t_in: i16) -> i32 {
        let t = i32::from(t_in >> 4);
        if self.repeat_t {
            if self.flip_t && (t & self.height) != 0 {
                self.height_mask - (t & self.height_mask)
            } else {
                t & self.height_mask
            }
        } else {
            t.clamp(0, self.height_mask)
        }
    }

    #[inline(always)]
    fn sample_fmt<const FMT: u8>(&self, vram: &Vram, s_in: i16, t_in: i16) -> (u16, u8) {
        let s = self.wrap_s(s_in);
        let t = self.wrap_t(t_in);
        let idx = (t << self.width_shift) + s;
        match FMT {
            1 => {
                // A3I5
                let pixel = read_tex_u8(vram, self.vram_base.wrapping_add(idx as u32));
                let color =
                    read_tex_pal_u16(vram, self.texpal_base + (u32::from(pixel & 0x1F) << 1));
                let alpha = ((pixel >> 3) & 0x1C) + (pixel >> 6);
                (color, alpha)
            }
            2 => {
                // 4-color
                let mut pixel = read_tex_u8(vram, self.vram_base.wrapping_add((idx >> 2) as u32));
                pixel = (pixel >> ((s & 0x3) << 1)) & 0x3;
                let color = read_tex_pal_u16(vram, self.texpal_base + (u32::from(pixel) << 1));
                let alpha = if pixel == 0 { self.alpha0 } else { 31 };
                (color, alpha)
            }
            3 => {
                // 16-color
                let mut pixel = read_tex_u8(vram, self.vram_base.wrapping_add((idx >> 1) as u32));
                pixel = if (s & 1) != 0 { pixel >> 4 } else { pixel & 0xF };
                let color = read_tex_pal_u16(vram, self.texpal_base + (u32::from(pixel) << 1));
                let alpha = if pixel == 0 { self.alpha0 } else { 31 };
                (color, alpha)
            }
            4 => {
                // 256-color
                let pixel = read_tex_u8(vram, self.vram_base.wrapping_add(idx as u32));
                let color = read_tex_pal_u16(vram, self.texpal_base + (u32::from(pixel) << 1));
                let alpha = if pixel == 0 { self.alpha0 } else { 31 };
                (color, alpha)
            }
            5 => {
                // 4x4 compressed
                let vramaddr = self
                    .vram_base
                    .wrapping_add((((t & 0x3FC) << (self.width_shift - 2)) + (s & 0x3FC)) as u32)
                    .wrapping_add((t & 0x3) as u32)
                    & 0x7_FFFF;

                let mut slot1addr = 0x2_0000 + ((vramaddr & 0x1_FFFC) >> 1);
                if vramaddr >= 0x4_0000 {
                    slot1addr += 0x1_0000;
                }

                let val = if (0x2_0000..0x4_0000).contains(&vramaddr) {
                    0
                } else {
                    read_tex_u8(vram, vramaddr) >> (2 * (s & 0x3))
                };

                let palinfo = read_tex_u16(vram, slot1addr);
                let paladdr = self.texpal_base + (u32::from(palinfo & 0x3FFF) << 2);

                match val & 0x3 {
                    0 => (read_tex_pal_u16(vram, paladdr), 31),
                    1 => (read_tex_pal_u16(vram, paladdr + 2), 31),
                    2 => {
                        let mode = palinfo >> 14;
                        let color = if mode == 1 {
                            let c0 = u32::from(read_tex_pal_u16(vram, paladdr));
                            let c1 = u32::from(read_tex_pal_u16(vram, paladdr + 2));
                            let r = ((c0 & 0x001F) + (c1 & 0x001F)) >> 1;
                            let g = (((c0 & 0x03E0) + (c1 & 0x03E0)) >> 1) & 0x03E0;
                            let b = (((c0 & 0x7C00) + (c1 & 0x7C00)) >> 1) & 0x7C00;
                            (r | g | b) as u16
                        } else if mode == 3 {
                            let c0 = u32::from(read_tex_pal_u16(vram, paladdr));
                            let c1 = u32::from(read_tex_pal_u16(vram, paladdr + 2));
                            let r = ((c0 & 0x001F) * 5 + (c1 & 0x001F) * 3) >> 3;
                            let g = (((c0 & 0x03E0) * 5 + (c1 & 0x03E0) * 3) >> 3) & 0x03E0;
                            let b = (((c0 & 0x7C00) * 5 + (c1 & 0x7C00) * 3) >> 3) & 0x7C00;
                            (r | g | b) as u16
                        } else {
                            read_tex_pal_u16(vram, paladdr + 4)
                        };
                        (color, 31)
                    }
                    _ => {
                        let mode = palinfo >> 14;
                        if mode == 2 {
                            (read_tex_pal_u16(vram, paladdr + 6), 31)
                        } else if mode == 3 {
                            let c0 = u32::from(read_tex_pal_u16(vram, paladdr));
                            let c1 = u32::from(read_tex_pal_u16(vram, paladdr + 2));
                            let r = ((c0 & 0x001F) * 3 + (c1 & 0x001F) * 5) >> 3;
                            let g = (((c0 & 0x03E0) * 3 + (c1 & 0x03E0) * 5) >> 3) & 0x03E0;
                            let b = (((c0 & 0x7C00) * 3 + (c1 & 0x7C00) * 5) >> 3) & 0x7C00;
                            ((r | g | b) as u16, 31)
                        } else {
                            (0, 0)
                        }
                    }
                }
            }
            6 => {
                // A5I3
                let pixel = read_tex_u8(vram, self.vram_base.wrapping_add(idx as u32));
                let color =
                    read_tex_pal_u16(vram, self.texpal_base + (u32::from(pixel & 0x7) << 1));
                let alpha = pixel >> 3;
                (color, alpha)
            }
            7 => {
                // Direct color
                let color = read_tex_u16(vram, self.vram_base.wrapping_add((idx << 1) as u32));
                let alpha = if (color & 0x8000) != 0 { 31 } else { 0 };
                (color, alpha)
            }
            _ => (0, 0),
        }
    }

    #[inline(always)]
    fn sample(&self, vram: &Vram, s_in: i16, t_in: i16) -> (u16, u8) {
        match self.fmt {
            1 => self.sample_fmt::<1>(vram, s_in, t_in),
            2 => self.sample_fmt::<2>(vram, s_in, t_in),
            3 => self.sample_fmt::<3>(vram, s_in, t_in),
            4 => self.sample_fmt::<4>(vram, s_in, t_in),
            5 => self.sample_fmt::<5>(vram, s_in, t_in),
            6 => self.sample_fmt::<6>(vram, s_in, t_in),
            7 => self.sample_fmt::<7>(vram, s_in, t_in),
            _ => (0, 0),
        }
    }
}

const RECIP_Z_LUT: [i32; 257] = {
    let mut t = [0i32; 257];
    let mut i = 1usize;
    while i <= 256 {
        t[i] = (1 << 22) / (i as i32);
        i += 1;
    }
    t
};

const RECIP_U32_LUT: [u64; 257] = {
    let mut t = [0u64; 257];
    let mut i = 1usize;
    while i <= 256 {
        t[i] = (1u64 << 32) / (i as u64);
        i += 1;
    }
    t
};

const RECIP_SLOPE_LUT: [i32; 193] = {
    let mut t = [0i32; 193];
    let mut i = 1usize;
    while i <= 192 {
        t[i] = (1 << 18) / (i as i32);
        i += 1;
    }
    t
};

#[derive(Clone, Copy, Debug, Default)]
struct Interpolator<const DIR: usize> {
    x0: i32,
    x1: i32,
    xdiff: i32,
    x: i32,
    shift: u32,
    linear: bool,
    wbuffer: bool,
    xrecip_z: i32,
    xdiff_recip: u64,
    w0n_shl: u32,
    w_diff: i32,
    den_base: i32,
    yfactor: u32,
}

impl<const DIR: usize> Interpolator<DIR> {
    fn setup(&mut self, x0: i32, x1: i32, w0: i32, w1: i32, wbuffer: bool) {
        self.x0 = x0;
        self.x1 = x1;
        self.xdiff = x1.wrapping_sub(x0);
        self.wbuffer = wbuffer;

        let mask = if DIR != 0 { 0x7E } else { 0x7F };
        self.linear = (w0 == w1) && ((w0 & mask) == 0) && ((w1 & mask) == 0);

        if self.xdiff != 0 {
            let xd = self.xdiff as u32;
            self.xrecip_z = if !wbuffer {
                if xd <= 256 { RECIP_Z_LUT[xd as usize] } else { (1 << 22) / self.xdiff }
            } else {
                0
            };
            self.xdiff_recip = if self.linear && self.xdiff > 0 {
                if xd <= 256 { RECIP_U32_LUT[xd as usize] } else { (1u64 << 32) / u64::from(xd) }
            } else {
                0
            };
        } else {
            self.xrecip_z = 0;
            self.xdiff_recip = 0;
        }

        let (w0n, w0d, w1d);
        if DIR != 0 {
            w0n = w0 >> 1;
            w0d = (w0 + ((w0 & !w1) & 1)) >> 1;
            w1d = w1 >> 1;
            self.shift = 9;
        } else {
            w0n = w0;
            w0d = w0;
            w1d = w1;
            self.shift = 8;
        }
        self.w0n_shl = (w0n as u32).wrapping_shl(self.shift);
        self.w_diff = w0d.wrapping_sub(w1d);
        self.den_base = self.xdiff.wrapping_mul(w1d);
    }

    #[inline(always)]
    fn calc_yfactor(&self, rx: i32) -> u32 {
        let num = (rx as u32).wrapping_mul(self.w0n_shl);
        let den = self.den_base.wrapping_add(rx.wrapping_mul(self.w_diff)) as u32;
        if den == 0 {
            return 0;
        }
        num / den
    }

    #[inline(always)]
    fn set_x(&mut self, x: i32) {
        let rx = x.wrapping_sub(self.x0);
        self.x = rx;
        if self.xdiff != 0 && (!self.linear || self.wbuffer) {
            self.yfactor = self.calc_yfactor(rx);
        }
    }

    /// Updates `x` without computing `yfactor` unless W-buffering needs it for depth.
    #[inline(always)]
    fn set_x_for_depth(&mut self, x: i32) {
        let rx = x.wrapping_sub(self.x0);
        self.x = rx;
        if self.wbuffer && self.xdiff != 0 {
            self.yfactor = self.calc_yfactor(rx);
        }
    }

    /// Computes `yfactor` after depth test passes (for Z-buffered non-linear spans).
    #[inline(always)]
    fn compute_yfactor_deferred(&mut self) {
        if !self.wbuffer && !self.linear && self.xdiff != 0 {
            self.yfactor = self.calc_yfactor(self.x);
        }
    }

    #[inline(always)]
    fn div_by_xdiff(&self, num: i64) -> i32 {
        if self.xdiff > 0 && (num as u64) < (1u64 << 32) {
            let n = num as u32;
            let d = self.xdiff as u32;
            let q = ((u64::from(n) * self.xdiff_recip) >> 32) as u32;
            (q + u32::from(n - q.wrapping_mul(d) >= d)) as i32
        } else {
            (num / i64::from(self.xdiff)) as i32
        }
    }

    #[inline(always)]
    fn interpolate(&self, y0: i32, y1: i32) -> i32 {
        if self.xdiff == 0 || y0 == y1 {
            return y0;
        }
        if !self.linear {
            if y0 < y1 {
                let d = (y1 - y0) as u32;
                y0.wrapping_add((d.wrapping_mul(self.yfactor) >> self.shift) as i32)
            } else {
                let d = (y0 - y1) as u32;
                let inv = (1u32 << self.shift).wrapping_sub(self.yfactor);
                y1.wrapping_add((d.wrapping_mul(inv) >> self.shift) as i32)
            }
        } else if y0 < y1 {
            y0.wrapping_add(self.div_by_xdiff(i64::from(y1 - y0) * i64::from(self.x)))
        } else {
            y1.wrapping_add(self.div_by_xdiff(i64::from(y0 - y1) * i64::from(self.xdiff - self.x)))
        }
    }

    /// Precomputes Z-buffer span constants `(z_base, z_step, z_asc)` for `DIR == 0`.
    #[inline(always)]
    fn z_span_params(&self, z0: i32, z1: i32) -> (i32, i64, bool) {
        if self.xdiff == 0 || z0 == z1 {
            (z0, 0, true)
        } else if z0 < z1 {
            let disp = (z1 - z0) >> 9;
            (z0, i64::from(disp) * i64::from(self.xrecip_z), true)
        } else {
            let disp = (z0 - z1) >> 9;
            (z1, i64::from(disp) * i64::from(self.xrecip_z), false)
        }
    }

    #[inline(always)]
    fn interpolate_z_fast(&self, z0: i32, z1: i32, z_base: i32, z_step: i64, z_asc: bool) -> i32 {
        if self.wbuffer {
            self.interpolate_z(z0, z1)
        } else if z_step == 0 {
            z_base
        } else {
            let factor = if z_asc { self.x } else { self.xdiff - self.x };
            z_base.wrapping_add(((z_step * i64::from(factor)) >> 13) as i32)
        }
    }

    #[inline]
    fn interpolate_z(&self, z0: i32, z1: i32) -> i32 {
        if self.xdiff == 0 || z0 == z1 {
            return z0;
        }
        if self.wbuffer {
            if z0 < z1 {
                z0.wrapping_add(
                    ((i64::from(z1 - z0) * i64::from(self.yfactor)) >> self.shift) as i32,
                )
            } else {
                let inv = (1u32 << self.shift).wrapping_sub(self.yfactor);
                z1.wrapping_add(((i64::from(z0 - z1) * i64::from(inv)) >> self.shift) as i32)
            }
        } else {
            let (base, mut disp, factor) =
                if z0 < z1 { (z0, z1 - z0, self.x) } else { (z1, z0 - z1, self.xdiff - self.x) };

            if DIR != 0 {
                let mut shift = 0u32;
                while disp > 0x3FF {
                    disp >>= 1;
                    shift += 1;
                }
                base.wrapping_add(
                    (((i64::from(disp) * i64::from(factor) * i64::from(self.xrecip_z)) >> 22)
                        << shift) as i32,
                )
            } else {
                disp >>= 9;
                base.wrapping_add(
                    ((i64::from(disp) * i64::from(factor) * i64::from(self.xrecip_z)) >> 13) as i32,
                )
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Slope<const SIDE: usize> {
    increment: i32,
    negative: bool,
    x_major: bool,
    interp: Interpolator<1>,
    x0: i32,
    xmin: i32,
    xmax: i32,
    xlen: i32,
    ylen: i32,
    dx: i32,
    y: i32,
    xcov_incr: i32,
}

impl<const SIDE: usize> Slope<SIDE> {
    fn setup_dummy(&mut self, x0: i32, wbuffer: bool) -> i32 {
        self.dx = 0;
        self.x0 = x0;
        self.xmin = x0;
        self.xmax = x0;
        self.increment = 0;
        self.x_major = false;
        self.negative = false;
        self.interp.setup(0, 0, 0, 0, wbuffer);
        self.interp.set_x(0);
        self.xcov_incr = 0;
        x0
    }

    #[allow(clippy::too_many_arguments)]
    fn setup(
        &mut self,
        x0: i32,
        x1: i32,
        y0: i32,
        y1: i32,
        w0: i32,
        w1: i32,
        y: i32,
        wbuffer: bool,
    ) -> i32 {
        self.x0 = x0;
        self.y = y;

        if x1 > x0 {
            self.xmin = x0;
            self.xmax = x1 - 1;
            self.negative = false;
        } else if x1 < x0 {
            self.xmin = x1;
            self.xmax = x0 - 1;
            self.negative = true;
        } else {
            self.xmin = x0;
            self.xmax = x0;
            self.negative = false;
        }

        self.xlen = self.xmax + 1 - self.xmin;
        self.ylen = y1 - y0;

        if self.ylen == 0 {
            self.increment = 0;
        } else if self.ylen == self.xlen && self.xlen != 1 {
            self.increment = 0x4_0000;
        } else {
            let yl = self.ylen as u32;
            let yrecip =
                if yl <= 192 { RECIP_SLOPE_LUT[yl as usize] } else { (1 << 18) / self.ylen };
            let mut inc = (x1 - x0).wrapping_mul(yrecip);
            if inc < 0 {
                inc = -inc;
            }
            self.increment = inc;
        }

        self.x_major = self.increment > 0x4_0000;

        if SIDE != 0 {
            if self.x_major {
                self.dx =
                    if self.negative { 0x2_0000 + 0x4_0000 } else { self.increment - 0x2_0000 };
            } else if self.increment != 0 {
                self.dx = if self.negative { 0x4_0000 } else { 0 };
            } else {
                self.dx = 0;
            }
        } else if self.x_major {
            self.dx = if self.negative { (self.increment - 0x2_0000) + 0x4_0000 } else { 0x2_0000 };
        } else if self.increment != 0 {
            self.dx = if self.negative { 0x4_0000 } else { 0 };
        } else {
            self.dx = 0;
        }

        self.dx = self.dx.wrapping_add((y - y0).wrapping_mul(self.increment));

        let x = self.x_val();

        let side_xor_neg = (SIDE != 0) ^ self.negative;
        let interp_offset = i32::from(self.increment >= 0x4_0000 && side_xor_neg);
        self.interp.setup(y0 - interp_offset, y1 - interp_offset, w0, w1, wbuffer);
        self.interp.set_x(y);

        if self.x_major {
            self.xcov_incr = (self.ylen << 10) / self.xlen;
        }

        x
    }

    fn step(&mut self) -> i32 {
        self.dx = self.dx.wrapping_add(self.increment);
        self.y += 1;
        let x = self.x_val();
        self.interp.set_x(self.y);
        x
    }

    #[inline]
    fn x_val(&self) -> i32 {
        let ret = if self.negative { self.x0 - (self.dx >> 18) } else { self.x0 + (self.dx >> 18) };
        ret.clamp(self.xmin, self.xmax)
    }

    fn edge_params<const SWAPPED: bool>(&self) -> (i32, i32) {
        if self.x_major {
            let mut length = 1;
            let side_xor_neg = (SIDE != 0) ^ self.negative;
            if !SWAPPED || SIDE != 0 {
                length = if side_xor_neg {
                    (self.dx >> 18) - ((self.dx - self.increment) >> 18)
                } else {
                    ((self.dx + self.increment) >> 18) - (self.dx >> 18)
                };
            }
            let mut startx = self.dx >> 18;
            if self.negative {
                startx = self.xlen - startx;
            }
            if SIDE != 0 {
                startx = startx - length + 1;
            }
            let startcov = (((startx << 10) + 0x1FF) * self.ylen) / self.xlen;
            let coverage = ((1u32 << 31)
                | (((startcov & 0x3FF) as u32) << 12)
                | ((self.xcov_incr & 0x3FF) as u32)) as i32;
            if SWAPPED {
                length = 1;
            }
            (length, coverage)
        } else {
            let length = 1;
            let coverage = if self.increment == 0 {
                if SWAPPED { 0 } else { 31 }
            } else {
                let mut cov = ((self.dx >> 9) + (self.increment >> 10)) >> 4;
                if (cov >> 5) != (self.dx >> 18) {
                    cov = 31;
                }
                cov &= 0x1F;
                let side_xor_neg = (SIDE != 0) ^ self.negative;
                if SWAPPED {
                    if side_xor_neg {
                        cov = 0x1F - cov;
                    }
                } else if !side_xor_neg {
                    cov = 0x1F - cov;
                }
                cov
            };
            (length, coverage)
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct RendererPolygon {
    poly_idx: usize,
    slope_l: Slope<0>,
    slope_r: Slope<1>,
    xl: i32,
    xr: i32,
    cur_vl: usize,
    cur_vr: usize,
    next_vl: usize,
    next_vr: usize,
}

#[derive(Clone, Copy)]
enum DepthTestMode {
    EqualZ,
    EqualW,
    LessThan,
    LessThanFrontFacing,
}

#[inline]
fn depth_test(mode: DepthTestMode, dstz: i32, z: i32, dstattr: u32) -> bool {
    match mode {
        DepthTestMode::EqualZ => (dstz.wrapping_sub(z).wrapping_add(0x200) as u32) <= 0x400,
        DepthTestMode::EqualW => (dstz.wrapping_sub(z).wrapping_add(0xFF) as u32) <= 0x1FE,
        DepthTestMode::LessThan => z < dstz,
        DepthTestMode::LessThanFrontFacing => {
            if (dstattr & 0x0040_0010) == 0x0000_0010 {
                z <= dstz
            } else {
                z < dstz
            }
        }
    }
}

#[inline]
fn read_tex_u8(vram: &Vram, addr: u32) -> u8 {
    vram.flat_texture[(addr as usize) & 0x7_FFFF]
}

#[inline]
fn read_tex_u16(vram: &Vram, addr: u32) -> u16 {
    let off = (addr as usize) & 0x7_FFFE;
    u16::from_le_bytes([vram.flat_texture[off], vram.flat_texture[off + 1]])
}

#[inline]
fn read_tex_pal_u16(vram: &Vram, addr: u32) -> u16 {
    let off = (addr as usize) & 0x1_FFFE;
    u16::from_le_bytes([vram.flat_tex_pal[off], vram.flat_tex_pal[off + 1]])
}

#[derive(Clone, Copy)]
struct FastSpan {
    y_off: usize,
    zl: i32,
    zr: i32,
    z_base: i32,
    z_step: i64,
    z_asc: bool,
    rl: i32,
    rr: i32,
    gl: i32,
    gr: i32,
    bl: i32,
    br: i32,
    sl: i32,
    sr: i32,
    tl: i32,
    tr: i32,
    polyattr: u32,
    polyalpha: u32,
    update_trans_depth: bool,
    alpha_ref: u32,
    depth_mode: DepthTestMode,
    tex: TexParams,
}

#[derive(Clone, Copy, Debug, Default)]
struct PolyYBounds {
    y_bottom: i16,
    is_shadow_mask: bool,
}

const BUCKET_NONE: u16 = 0xFFFF;

/// Hardware-accurate single-threaded software 3D rasterizer (256x192, 6-bit RGB + 5-bit alpha).
#[derive(Clone)]
pub struct SoftRenderer3d {
    polygon_list: Box<[RendererPolygon; 2048]>,
    poly_bounds: Box<[PolyYBounds; 2048]>,
    y_bucket_head: [u16; 192],
    y_bucket_tail: [u16; 192],
    y_bucket_next: Box<[u16; 2048]>,
    active_polys: Box<[u16; 2048]>,
    active_scratch: Box<[u16; 2048]>,
    active_len: usize,
    color_buffer: Box<[u32; BUFFER_SIZE * 2]>,
    depth_buffer: Box<[u32; BUFFER_SIZE * 2]>,
    attr_buffer: Box<[u32; BUFFER_SIZE * 2]>,
    stencil_buffer: Box<[u8; 256 * 2]>,
    prev_is_shadow_mask: bool,
    frame_identical: bool,
    force_rerender: bool,
    scrolled_line: [u32; 256],
}

impl Default for SoftRenderer3d {
    fn default() -> Self {
        Self::new()
    }
}

impl SoftRenderer3d {
    /// Creates and clears a new software 3D renderer.
    #[must_use]
    pub fn new() -> Self {
        Self {
            polygon_list: Box::new([RendererPolygon::default(); 2048]),
            poly_bounds: Box::new([PolyYBounds::default(); 2048]),
            y_bucket_head: [BUCKET_NONE; 192],
            y_bucket_tail: [BUCKET_NONE; 192],
            y_bucket_next: Box::new([BUCKET_NONE; 2048]),
            active_polys: Box::new([0u16; 2048]),
            active_scratch: Box::new([0u16; 2048]),
            active_len: 0,
            color_buffer: Box::new([0u32; BUFFER_SIZE * 2]),
            depth_buffer: Box::new([0u32; BUFFER_SIZE * 2]),
            attr_buffer: Box::new([0u32; BUFFER_SIZE * 2]),
            stencil_buffer: Box::new([0u8; 256 * 2]),
            prev_is_shadow_mask: false,
            frame_identical: false,
            force_rerender: true,
            scrolled_line: [0u32; 256],
        }
    }

    #[inline(always)]
    fn alpha_blend(gpu3d: &Gpu3d, srccolor: u32, dstcolor: u32, alpha: u32) -> u32 {
        let mut dstalpha = dstcolor >> 24;
        if dstalpha == 0 {
            return srccolor;
        }

        let out_rgb = if (gpu3d.render_disp_cnt & (1 << 3)) != 0 {
            let a1 = alpha + 1;
            let inv = 32 - a1;
            let rb = ((((srccolor & 0x003F_003F) * a1) + ((dstcolor & 0x003F_003F) * inv)) >> 5)
                & 0x003F_003F;
            let g = ((((srccolor & 0x0000_3F00) * a1) + ((dstcolor & 0x0000_3F00) * inv)) >> 5)
                & 0x0000_3F00;
            rb | g
        } else {
            srccolor & 0x003F_3F3F
        };

        if alpha > dstalpha {
            dstalpha = alpha;
        }
        out_rgb | (dstalpha << 24)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn render_pixel(
        gpu3d: &Gpu3d,
        vram: &Vram,
        polygon: &Polygon,
        tex: &TexParams,
        mut vr: u8,
        mut vg: u8,
        mut vb: u8,
        s: i16,
        t: i16,
    ) -> u32 {
        let blendmode = (polygon.attr >> 4) & 0x3;
        let polyalpha = ((polygon.attr >> 16) & 0x1F) as u8;
        let wireframe = polyalpha == 0;

        if blendmode == 2 {
            if (gpu3d.render_disp_cnt & (1 << 1)) != 0 {
                vg = vr;
                vb = vr;
            } else {
                let toon = gpu3d.render_toon_table[usize::from(vr >> 1)];
                vr = C5TO6[(toon & 0x1F) as usize] as u8;
                vg = C5TO6[((toon >> 5) & 0x1F) as usize] as u8;
                vb = C5TO6[((toon >> 10) & 0x1F) as usize] as u8;
            }
        }

        let (mut r, mut g, mut b, mut a): (u32, u32, u32, u32);
        if tex.fmt != 0 {
            let (tcolor, talpha) = tex.sample(vram, s, t);
            let tr = C5TO6[(tcolor & 0x1F) as usize];
            let tg = C5TO6[((tcolor >> 5) & 0x1F) as usize];
            let tb = C5TO6[((tcolor >> 10) & 0x1F) as usize];

            if (blendmode & 0x1) != 0 {
                // decal
                if talpha == 0 {
                    r = u32::from(vr);
                    g = u32::from(vg);
                    b = u32::from(vb);
                } else if talpha == 31 {
                    r = tr;
                    g = tg;
                    b = tb;
                } else {
                    let ta = u32::from(talpha);
                    r = ((tr * ta) + (u32::from(vr) * (31 - ta))) >> 5;
                    g = ((tg * ta) + (u32::from(vg) * (31 - ta))) >> 5;
                    b = ((tb * ta) + (u32::from(vb) * (31 - ta))) >> 5;
                }
                a = u32::from(polyalpha);
            } else {
                // modulate
                r = ((tr + 1) * (u32::from(vr) + 1) - 1) >> 6;
                g = ((tg + 1) * (u32::from(vg) + 1) - 1) >> 6;
                b = ((tb + 1) * (u32::from(vb) + 1) - 1) >> 6;
                a = ((u32::from(talpha) + 1) * (u32::from(polyalpha) + 1) - 1) >> 5;
            }
        } else {
            r = u32::from(vr);
            g = u32::from(vg);
            b = u32::from(vb);
            a = u32::from(polyalpha);
        }

        if blendmode == 2 && (gpu3d.render_disp_cnt & (1 << 1)) != 0 {
            let toon = gpu3d.render_toon_table[usize::from(vr >> 1)];
            let tr = C5TO6[(toon & 0x1F) as usize];
            let tg = C5TO6[((toon >> 5) & 0x1F) as usize];
            let tb = C5TO6[((toon >> 10) & 0x1F) as usize];
            r = (r + tr).min(63);
            g = (g + tg).min(63);
            b = (b + tb).min(63);
        }

        if wireframe {
            a = 31;
        }
        r | (g << 8) | (b << 16) | (a << 24)
    }

    #[inline(always)]
    fn plot_translucent_pixel(
        &mut self,
        gpu3d: &Gpu3d,
        pixeladdr: usize,
        color: u32,
        z: Option<u32>,
        polyattr: u32,
        shadow: bool,
    ) {
        let dstattr = self.attr_buffer[pixeladdr];
        let mut attr = (polyattr & 0xE0F0)
            | ((polyattr >> 8) & 0xFF_0000)
            | (1 << 22)
            | (dstattr & 0xFF00_1F0F);

        if shadow {
            if (dstattr & (1 << 22)) != 0 {
                if (dstattr & 0x007F_0000) == (attr & 0x007F_0000) {
                    return;
                }
            } else if (dstattr & 0x3F00_0000) == (polyattr & 0x3F00_0000) {
                return;
            }
        } else if (dstattr & 0x007F_0000) == (attr & 0x007F_0000) {
            return;
        }

        if (dstattr & (1 << 15)) == 0 {
            attr &= !(1 << 15);
        }

        let blended = Self::alpha_blend(gpu3d, color, self.color_buffer[pixeladdr], color >> 24);
        if let Some(zv) = z {
            self.depth_buffer[pixeladdr] = zv;
        }
        self.color_buffer[pixeladdr] = blended;
        self.attr_buffer[pixeladdr] = attr;
    }

    fn setup_polygon_left_edge(gpu3d: &Gpu3d, rp: &mut RendererPolygon, y: i32) {
        let polygon = &gpu3d.polygon_ram[rp.poly_idx];
        let nverts = polygon.num_vertices as usize;
        let vbot = polygon.v_bottom as usize;

        while y >= gpu3d.vertex_ram[polygon.vertices[rp.next_vl] as usize].final_position[1]
            && rp.cur_vl != vbot
        {
            rp.cur_vl = rp.next_vl;
            if polygon.facing_view {
                rp.next_vl += 1;
                if rp.next_vl >= nverts {
                    rp.next_vl = 0;
                }
            } else if rp.cur_vl == 0 {
                rp.next_vl = nverts - 1;
            } else {
                rp.next_vl = rp.cur_vl - 1;
            }
        }

        let vcur = &gpu3d.vertex_ram[polygon.vertices[rp.cur_vl] as usize];
        let vnext = &gpu3d.vertex_ram[polygon.vertices[rp.next_vl] as usize];
        rp.xl = rp.slope_l.setup(
            vcur.final_position[0],
            vnext.final_position[0],
            vcur.final_position[1],
            vnext.final_position[1],
            polygon.final_w[rp.cur_vl],
            polygon.final_w[rp.next_vl],
            y,
            polygon.w_buffer,
        );
    }

    fn setup_polygon_right_edge(gpu3d: &Gpu3d, rp: &mut RendererPolygon, y: i32) {
        let polygon = &gpu3d.polygon_ram[rp.poly_idx];
        let nverts = polygon.num_vertices as usize;
        let vbot = polygon.v_bottom as usize;

        while y >= gpu3d.vertex_ram[polygon.vertices[rp.next_vr] as usize].final_position[1]
            && rp.cur_vr != vbot
        {
            rp.cur_vr = rp.next_vr;
            if polygon.facing_view {
                if rp.cur_vr == 0 {
                    rp.next_vr = nverts - 1;
                } else {
                    rp.next_vr = rp.cur_vr - 1;
                }
            } else {
                rp.next_vr += 1;
                if rp.next_vr >= nverts {
                    rp.next_vr = 0;
                }
            }
        }

        let vcur = &gpu3d.vertex_ram[polygon.vertices[rp.cur_vr] as usize];
        let vnext = &gpu3d.vertex_ram[polygon.vertices[rp.next_vr] as usize];
        rp.xr = rp.slope_r.setup(
            vcur.final_position[0],
            vnext.final_position[0],
            vcur.final_position[1],
            vnext.final_position[1],
            polygon.final_w[rp.cur_vr],
            polygon.final_w[rp.next_vr],
            y,
            polygon.w_buffer,
        );
    }

    fn setup_polygon(gpu3d: &Gpu3d, rp: &mut RendererPolygon, poly_idx: usize) {
        let polygon = &gpu3d.polygon_ram[poly_idx];
        let nverts = polygon.num_vertices as usize;
        let mut vtop = polygon.v_top as usize;
        let mut vbot;
        let ytop = polygon.y_top;
        let ybot = polygon.y_bottom;

        rp.poly_idx = poly_idx;
        rp.cur_vl = vtop;
        rp.cur_vr = vtop;

        if polygon.facing_view {
            rp.next_vl = if rp.cur_vl + 1 >= nverts { 0 } else { rp.cur_vl + 1 };
            rp.next_vr = if rp.cur_vr == 0 { nverts - 1 } else { rp.cur_vr - 1 };
        } else {
            rp.next_vl = if rp.cur_vl == 0 { nverts - 1 } else { rp.cur_vl - 1 };
            rp.next_vr = if rp.cur_vr + 1 >= nverts { 0 } else { rp.cur_vr + 1 };
        }

        if ybot == ytop {
            vtop = 0;
            vbot = 0;
            let vx =
                |idx: usize| gpu3d.vertex_ram[polygon.vertices[idx] as usize].final_position[0];

            let i = 1;
            if vx(i) < vx(vtop) {
                vtop = i;
            }
            if vx(i) > vx(vbot) {
                vbot = i;
            }
            let i = nverts - 1;
            if vx(i) < vx(vtop) {
                vtop = i;
            }
            if vx(i) > vx(vbot) {
                vbot = i;
            }

            rp.cur_vl = vtop;
            rp.next_vl = vtop;
            rp.cur_vr = vbot;
            rp.next_vr = vbot;

            rp.xl = rp.slope_l.setup_dummy(vx(rp.cur_vl), polygon.w_buffer);
            rp.xr = rp.slope_r.setup_dummy(vx(rp.cur_vr), polygon.w_buffer);
        } else {
            Self::setup_polygon_left_edge(gpu3d, rp, ytop);
            Self::setup_polygon_right_edge(gpu3d, rp, ytop);
        }
    }

    fn render_shadow_mask_scanline(&mut self, gpu3d: &Gpu3d, rp_idx: usize, y: i32) {
        let mut rp = self.polygon_list[rp_idx];
        let polygon = &gpu3d.polygon_ram[rp.poly_idx];

        let mut polyalpha = (polygon.attr >> 16) & 0x1F;
        let wireframe = polyalpha == 0;

        let depth_mode = if (polygon.attr & (1 << 14)) != 0 {
            if polygon.w_buffer { DepthTestMode::EqualW } else { DepthTestMode::EqualZ }
        } else if polygon.facing_view {
            DepthTestMode::LessThanFrontFacing
        } else {
            DepthTestMode::LessThan
        };

        let stencil_base = 256 * ((y as usize) & 0x1);
        if !self.prev_is_shadow_mask {
            self.stencil_buffer[stencil_base..stencil_base + 256].fill(0);
        }
        self.prev_is_shadow_mask = true;

        if polygon.y_top != polygon.y_bottom {
            if y >= gpu3d.vertex_ram[polygon.vertices[rp.next_vl] as usize].final_position[1]
                && rp.cur_vl != polygon.v_bottom as usize
            {
                Self::setup_polygon_left_edge(gpu3d, &mut rp, y);
            }
            if y >= gpu3d.vertex_ram[polygon.vertices[rp.next_vr] as usize].final_position[1]
                && rp.cur_vr != polygon.v_bottom as usize
            {
                Self::setup_polygon_right_edge(gpu3d, &mut rp, y);
            }
        }

        let mut xstart = rp.xl;
        let mut xend = rp.xr;

        let mut wl =
            rp.slope_l.interp.interpolate(polygon.final_w[rp.cur_vl], polygon.final_w[rp.next_vl]);
        let mut wr =
            rp.slope_r.interp.interpolate(polygon.final_w[rp.cur_vr], polygon.final_w[rp.next_vr]);
        let mut zl = rp
            .slope_l
            .interp
            .interpolate_z(polygon.final_z[rp.cur_vl], polygon.final_z[rp.next_vl]);
        let mut zr = rp
            .slope_r
            .interp
            .interpolate_z(polygon.final_z[rp.cur_vr], polygon.final_z[rp.next_vr]);

        if rp.slope_r.increment == 0 && (rp.slope_l.increment != 0 || xstart != xend) && xend != 0 {
            xend -= 1;
        }

        let (l_edgelen, r_edgelen, l_filledge, r_filledge);
        if xstart > xend {
            let vlnext = &gpu3d.vertex_ram[polygon.vertices[rp.next_vr] as usize];
            let vrnext = &gpu3d.vertex_ram[polygon.vertices[rp.next_vl] as usize];

            let (ll, _) = rp.slope_r.edge_params::<true>();
            let (rl, _) = rp.slope_l.edge_params::<true>();
            l_edgelen = ll;
            r_edgelen = rl;

            core::mem::swap(&mut xstart, &mut xend);
            core::mem::swap(&mut wl, &mut wr);
            core::mem::swap(&mut zl, &mut zr);

            if (gpu3d.render_disp_cnt & ((1 << 4) | (1 << 5))) != 0
                || (polyalpha < 31 && (gpu3d.render_disp_cnt & (1 << 3)) != 0)
                || wireframe
            {
                l_filledge = true;
                r_filledge = true;
            } else {
                l_filledge = (rp.slope_r.negative || !rp.slope_r.x_major)
                    || (y == polygon.y_bottom - 1
                        && rp.slope_r.x_major
                        && vlnext.final_position[0] != vrnext.final_position[0]);
                r_filledge = (!rp.slope_l.negative && rp.slope_l.x_major)
                    || (!(rp.slope_l.negative && rp.slope_l.x_major) && rp.slope_r.increment == 0)
                    || (y == polygon.y_bottom - 1
                        && rp.slope_l.x_major
                        && vlnext.final_position[0] != vrnext.final_position[0]);
            }
        } else {
            let vlnext = &gpu3d.vertex_ram[polygon.vertices[rp.next_vl] as usize];
            let vrnext = &gpu3d.vertex_ram[polygon.vertices[rp.next_vr] as usize];

            let (ll, _) = rp.slope_l.edge_params::<false>();
            let (rl, _) = rp.slope_r.edge_params::<false>();
            l_edgelen = ll;
            r_edgelen = rl;

            if (gpu3d.render_disp_cnt & ((1 << 4) | (1 << 5))) != 0
                || (polyalpha < 31 && (gpu3d.render_disp_cnt & (1 << 3)) != 0)
                || wireframe
            {
                l_filledge = true;
                r_filledge = true;
            } else {
                l_filledge = ((rp.slope_l.negative || !rp.slope_l.x_major)
                    || (y == polygon.y_bottom - 1
                        && rp.slope_l.x_major
                        && vlnext.final_position[0] != vrnext.final_position[0]))
                    || (rp.slope_l.increment == rp.slope_r.increment
                        && xstart + l_edgelen == xend + 1);
                r_filledge = (!rp.slope_r.negative && rp.slope_r.x_major)
                    || rp.slope_r.increment == 0
                    || (y == polygon.y_bottom - 1
                        && rp.slope_r.x_major
                        && vlnext.final_position[0] != vrnext.final_position[0]);
            }
        }

        if wireframe {
            polyalpha = 31;
        }
        if polyalpha <= u32::from(gpu3d.render_alpha_ref) {
            self.polygon_list[rp_idx] = rp;
            return;
        }

        let yedge = if y == polygon.y_top {
            0x4
        } else if y == polygon.y_bottom - 1 {
            0x8
        } else {
            0
        };

        let mut x = xstart.max(0);
        let mut interp_x = Interpolator::<0>::default();
        interp_x.setup(xstart, xend + 1, wl, wr, polygon.w_buffer);

        let y_off = FIRST_PIXEL_OFFSET + (y as usize) * SCANLINE_WIDTH;

        // Part 1: left edge
        let xlimit = (xstart + l_edgelen).min(xend + 1).min(256);
        if !l_filledge {
            x = xlimit;
        } else {
            while x < xlimit {
                let mut pixeladdr = y_off + x as usize;
                interp_x.set_x(x);
                let z = interp_x.interpolate_z(zl, zr);
                let dstattr = self.attr_buffer[pixeladdr];
                if !depth_test(depth_mode, self.depth_buffer[pixeladdr] as i32, z, dstattr) {
                    self.stencil_buffer[stencil_base + x as usize] = 1;
                }
                if (dstattr & 0xF) != 0 {
                    pixeladdr += BUFFER_SIZE;
                    if !depth_test(
                        depth_mode,
                        self.depth_buffer[pixeladdr] as i32,
                        z,
                        self.attr_buffer[pixeladdr],
                    ) {
                        self.stencil_buffer[stencil_base + x as usize] |= 0x2;
                    }
                }
                x += 1;
            }
        }

        // Part 2: polygon inside
        let xlimit = (xend - r_edgelen + 1).min(xend + 1).min(256);
        if wireframe && yedge == 0 {
            x = x.max(xlimit);
        } else {
            while x < xlimit {
                let mut pixeladdr = y_off + x as usize;
                interp_x.set_x(x);
                let z = interp_x.interpolate_z(zl, zr);
                let dstattr = self.attr_buffer[pixeladdr];
                if !depth_test(depth_mode, self.depth_buffer[pixeladdr] as i32, z, dstattr) {
                    self.stencil_buffer[stencil_base + x as usize] = 1;
                }
                if (dstattr & 0xF) != 0 {
                    pixeladdr += BUFFER_SIZE;
                    if !depth_test(
                        depth_mode,
                        self.depth_buffer[pixeladdr] as i32,
                        z,
                        self.attr_buffer[pixeladdr],
                    ) {
                        self.stencil_buffer[stencil_base + x as usize] |= 0x2;
                    }
                }
                x += 1;
            }
        }

        // Part 3: right edge
        let xlimit = (xend + 1).min(256);
        if r_filledge {
            while x < xlimit {
                let mut pixeladdr = y_off + x as usize;
                interp_x.set_x(x);
                let z = interp_x.interpolate_z(zl, zr);
                let dstattr = self.attr_buffer[pixeladdr];
                if !depth_test(depth_mode, self.depth_buffer[pixeladdr] as i32, z, dstattr) {
                    self.stencil_buffer[stencil_base + x as usize] = 1;
                }
                if (dstattr & 0xF) != 0 {
                    pixeladdr += BUFFER_SIZE;
                    if !depth_test(
                        depth_mode,
                        self.depth_buffer[pixeladdr] as i32,
                        z,
                        self.attr_buffer[pixeladdr],
                    ) {
                        self.stencil_buffer[stencil_base + x as usize] |= 0x2;
                    }
                }
                x += 1;
            }
        }

        rp.xl = rp.slope_l.step();
        rp.xr = rp.slope_r.step();
        self.polygon_list[rp_idx] = rp;
    }

    fn render_polygon_scanline(&mut self, gpu3d: &Gpu3d, vram: &Vram, rp_idx: usize, y: i32) {
        let mut rp = self.polygon_list[rp_idx];
        let polygon = &gpu3d.polygon_ram[rp.poly_idx];

        let mut polyattr = polygon.attr & 0x3F00_8000;
        if !polygon.facing_view {
            polyattr |= 1 << 4;
        }

        let polyalpha = (polygon.attr >> 16) & 0x1F;
        let wireframe = polyalpha == 0;

        let depth_mode = if (polygon.attr & (1 << 14)) != 0 {
            if polygon.w_buffer { DepthTestMode::EqualW } else { DepthTestMode::EqualZ }
        } else if polygon.facing_view {
            DepthTestMode::LessThanFrontFacing
        } else {
            DepthTestMode::LessThan
        };

        self.prev_is_shadow_mask = false;

        if polygon.y_top != polygon.y_bottom {
            if y >= gpu3d.vertex_ram[polygon.vertices[rp.next_vl] as usize].final_position[1]
                && rp.cur_vl != polygon.v_bottom as usize
            {
                Self::setup_polygon_left_edge(gpu3d, &mut rp, y);
            }
            if y >= gpu3d.vertex_ram[polygon.vertices[rp.next_vr] as usize].final_position[1]
                && rp.cur_vr != polygon.v_bottom as usize
            {
                Self::setup_polygon_right_edge(gpu3d, &mut rp, y);
            }
        }

        let mut xstart = rp.xl;
        let mut xend = rp.xr;

        let mut wl =
            rp.slope_l.interp.interpolate(polygon.final_w[rp.cur_vl], polygon.final_w[rp.next_vl]);
        let mut wr =
            rp.slope_r.interp.interpolate(polygon.final_w[rp.cur_vr], polygon.final_w[rp.next_vr]);
        let mut zl = rp
            .slope_l
            .interp
            .interpolate_z(polygon.final_z[rp.cur_vl], polygon.final_z[rp.next_vl]);
        let mut zr = rp
            .slope_r
            .interp
            .interpolate_z(polygon.final_z[rp.cur_vr], polygon.final_z[rp.next_vr]);

        if rp.slope_r.increment == 0 && (rp.slope_l.increment != 0 || xstart != xend) && xend != 0 {
            xend -= 1;
        }

        let (
            vlcur,
            vlnext,
            vrcur,
            vrnext,
            interp_start,
            interp_end,
            l_edgelen,
            l_edgecov,
            r_edgelen,
            r_edgecov,
            l_filledge,
            r_filledge,
        );

        if xstart > xend {
            vlcur = &gpu3d.vertex_ram[polygon.vertices[rp.cur_vr] as usize];
            vlnext = &gpu3d.vertex_ram[polygon.vertices[rp.next_vr] as usize];
            vrcur = &gpu3d.vertex_ram[polygon.vertices[rp.cur_vl] as usize];
            vrnext = &gpu3d.vertex_ram[polygon.vertices[rp.next_vl] as usize];

            interp_start = rp.slope_r.interp;
            interp_end = rp.slope_l.interp;

            let (ll, lc) = rp.slope_r.edge_params::<true>();
            let (rl, rc) = rp.slope_l.edge_params::<true>();
            l_edgelen = ll;
            l_edgecov = lc;
            r_edgelen = rl;
            r_edgecov = rc;

            core::mem::swap(&mut xstart, &mut xend);
            core::mem::swap(&mut wl, &mut wr);
            core::mem::swap(&mut zl, &mut zr);

            if (gpu3d.render_disp_cnt & ((1 << 4) | (1 << 5))) != 0
                || (polyalpha < 31 && (gpu3d.render_disp_cnt & (1 << 3)) != 0)
                || wireframe
            {
                l_filledge = true;
                r_filledge = true;
            } else {
                l_filledge = (rp.slope_r.negative || !rp.slope_r.x_major)
                    || (y == polygon.y_bottom - 1
                        && rp.slope_r.x_major
                        && vlnext.final_position[0] != vrnext.final_position[0]);
                r_filledge = (!rp.slope_l.negative && rp.slope_l.x_major)
                    || (!(rp.slope_l.negative && rp.slope_l.x_major) && rp.slope_r.increment == 0)
                    || (y == polygon.y_bottom - 1
                        && rp.slope_l.x_major
                        && vlnext.final_position[0] != vrnext.final_position[0]);
            }
        } else {
            vlcur = &gpu3d.vertex_ram[polygon.vertices[rp.cur_vl] as usize];
            vlnext = &gpu3d.vertex_ram[polygon.vertices[rp.next_vl] as usize];
            vrcur = &gpu3d.vertex_ram[polygon.vertices[rp.cur_vr] as usize];
            vrnext = &gpu3d.vertex_ram[polygon.vertices[rp.next_vr] as usize];

            interp_start = rp.slope_l.interp;
            interp_end = rp.slope_r.interp;

            let (ll, lc) = rp.slope_l.edge_params::<false>();
            let (rl, rc) = rp.slope_r.edge_params::<false>();
            l_edgelen = ll;
            l_edgecov = lc;
            r_edgelen = rl;
            r_edgecov = rc;

            if (gpu3d.render_disp_cnt & ((1 << 4) | (1 << 5))) != 0
                || (polyalpha < 31 && (gpu3d.render_disp_cnt & (1 << 3)) != 0)
                || wireframe
            {
                l_filledge = true;
                r_filledge = true;
            } else {
                l_filledge = ((rp.slope_l.negative || !rp.slope_l.x_major)
                    || (y == polygon.y_bottom - 1
                        && rp.slope_l.x_major
                        && vlnext.final_position[0] != vrnext.final_position[0]))
                    || (rp.slope_l.increment == rp.slope_r.increment
                        && xstart + l_edgelen == xend + 1);
                r_filledge = (!rp.slope_r.negative && rp.slope_r.x_major)
                    || rp.slope_r.increment == 0
                    || (y == polygon.y_bottom - 1
                        && rp.slope_r.x_major
                        && vlnext.final_position[0] != vrnext.final_position[0]);
            }
        }

        let rl = interp_start.interpolate(vlcur.final_color[0], vlnext.final_color[0]);
        let gl = interp_start.interpolate(vlcur.final_color[1], vlnext.final_color[1]);
        let bl = interp_start.interpolate(vlcur.final_color[2], vlnext.final_color[2]);
        let sl = interp_start
            .interpolate(i32::from(vlcur.tex_coords[0]), i32::from(vlnext.tex_coords[0]));
        let tl = interp_start
            .interpolate(i32::from(vlcur.tex_coords[1]), i32::from(vlnext.tex_coords[1]));

        let rr = interp_end.interpolate(vrcur.final_color[0], vrnext.final_color[0]);
        let gr = interp_end.interpolate(vrcur.final_color[1], vrnext.final_color[1]);
        let br = interp_end.interpolate(vrcur.final_color[2], vrnext.final_color[2]);
        let sr =
            interp_end.interpolate(i32::from(vrcur.tex_coords[0]), i32::from(vrnext.tex_coords[0]));
        let tr =
            interp_end.interpolate(i32::from(vrcur.tex_coords[1]), i32::from(vrnext.tex_coords[1]));

        let yedge: u32 = if y == polygon.y_top {
            0x4
        } else if y == polygon.y_bottom - 1 {
            0x8
        } else {
            0
        };

        let mut x = xstart.max(0);
        let mut interp_x = Interpolator::<0>::default();
        interp_x.setup(xstart, xend + 1, wl, wr, polygon.w_buffer);

        let y_off = FIRST_PIXEL_OFFSET + (y as usize) * SCANLINE_WIDTH;
        let stencil_base = 256 * ((y as usize) & 0x1);
        let aa_enabled = (gpu3d.render_disp_cnt & (1 << 4)) != 0;
        let blendmode = (polygon.attr >> 4) & 0x3;
        let tex = TexParams::from_polygon(polygon, (gpu3d.render_disp_cnt & 1) != 0);
        let (z_base, z_step, z_asc) = interp_x.z_span_params(zl, zr);
        let can_fast_modulate = !polygon.is_shadow && !wireframe && blendmode == 0;

        if can_fast_modulate && !aa_enabled {
            let x1 = (xstart + l_edgelen).min(xend + 1).min(256);
            let x2 = (xend - r_edgelen + 1).min(xend + 1).min(256);
            let x3 = (xend + 1).min(256);
            let span = FastSpan {
                y_off,
                zl,
                zr,
                z_base,
                z_step,
                z_asc,
                rl,
                rr,
                gl,
                gr,
                bl,
                br,
                sl,
                sr,
                tl,
                tr,
                polyattr,
                polyalpha,
                update_trans_depth: (polygon.attr & (1 << 11)) != 0,
                alpha_ref: u32::from(gpu3d.render_alpha_ref),
                depth_mode,
                tex,
            };

            if l_filledge {
                self.dispatch_fast_span(gpu3d, vram, &mut interp_x, &span, x, x1, yedge | 0x1);
            }
            x = x.max(x1);
            self.dispatch_fast_span(gpu3d, vram, &mut interp_x, &span, x, x2, yedge);
            x = x.max(x2);
            if r_filledge {
                self.dispatch_fast_span(gpu3d, vram, &mut interp_x, &span, x, x3, yedge | 0x2);
            }

            rp.xl = rp.slope_l.step();
            rp.xr = rp.slope_r.step();
            self.polygon_list[rp_idx] = rp;
            return;
        }

        // Part 1: left edge
        let edge = yedge | 0x1;
        let xlimit = (xstart + l_edgelen).min(xend + 1).min(256);
        let mut xcov = if l_edgecov < 0 {
            let v = (l_edgecov >> 12) & 0x3FF;
            if v == 0x3FF { 0 } else { v }
        } else {
            0
        };

        if !l_filledge {
            x = xlimit;
        } else {
            while x < xlimit {
                let mut pixeladdr = y_off + x as usize;
                let mut dstattr = self.attr_buffer[pixeladdr];
                if polygon.is_shadow {
                    let stencil = self.stencil_buffer[stencil_base + x as usize];
                    if stencil == 0 {
                        x += 1;
                        continue;
                    }
                    if (stencil & 0x1) == 0 {
                        pixeladdr += BUFFER_SIZE;
                    }
                    if (stencil & 0x2) == 0 {
                        dstattr &= !0xF;
                    }
                }

                interp_x.set_x_for_depth(x);
                let z = interp_x.interpolate_z_fast(zl, zr, z_base, z_step, z_asc);
                if !depth_test(depth_mode, self.depth_buffer[pixeladdr] as i32, z, dstattr) {
                    if (dstattr & 0xF) == 0 || pixeladdr >= BUFFER_SIZE {
                        x += 1;
                        continue;
                    }
                    pixeladdr += BUFFER_SIZE;
                    dstattr = self.attr_buffer[pixeladdr];
                    if !depth_test(depth_mode, self.depth_buffer[pixeladdr] as i32, z, dstattr) {
                        x += 1;
                        continue;
                    }
                }

                interp_x.compute_yfactor_deferred();
                let vr = (interp_x.interpolate(rl, rr) >> 3) as u8;
                let vg = (interp_x.interpolate(gl, gr) >> 3) as u8;
                let vb = (interp_x.interpolate(bl, br) >> 3) as u8;
                let (s, t) = if tex.fmt != 0 {
                    (interp_x.interpolate(sl, sr) as i16, interp_x.interpolate(tl, tr) as i16)
                } else {
                    (0, 0)
                };

                let color = Self::render_pixel(gpu3d, vram, polygon, &tex, vr, vg, vb, s, t);
                let alpha = (color >> 24) as u8;
                if alpha <= gpu3d.render_alpha_ref {
                    x += 1;
                    continue;
                }

                if alpha == 31 {
                    let mut attr = polyattr | edge;
                    if aa_enabled {
                        let cov = if l_edgecov < 0 {
                            let c = (xcov >> 5).min(31);
                            xcov += l_edgecov & 0x3FF;
                            c as u32
                        } else {
                            l_edgecov as u32
                        };
                        attr |= cov << 8;
                        if pixeladdr < BUFFER_SIZE {
                            self.color_buffer[pixeladdr + BUFFER_SIZE] =
                                self.color_buffer[pixeladdr];
                            self.depth_buffer[pixeladdr + BUFFER_SIZE] =
                                self.depth_buffer[pixeladdr];
                            self.attr_buffer[pixeladdr + BUFFER_SIZE] = self.attr_buffer[pixeladdr];
                        }
                    }
                    self.depth_buffer[pixeladdr] = z as u32;
                    self.color_buffer[pixeladdr] = color;
                    self.attr_buffer[pixeladdr] = attr;
                } else {
                    let zw = if (polygon.attr & (1 << 11)) != 0 { Some(z as u32) } else { None };
                    self.plot_translucent_pixel(
                        gpu3d,
                        pixeladdr,
                        color,
                        zw,
                        polyattr,
                        polygon.is_shadow,
                    );
                    if (dstattr & 0xF) != 0 && pixeladdr < BUFFER_SIZE {
                        self.plot_translucent_pixel(
                            gpu3d,
                            pixeladdr + BUFFER_SIZE,
                            color,
                            zw,
                            polyattr,
                            polygon.is_shadow,
                        );
                    }
                }
                x += 1;
            }
        }

        // Part 2: polygon inside (AA has no effect when yedge == 0!)
        let edge = yedge;
        let xlimit = (xend - r_edgelen + 1).min(xend + 1).min(256);
        if wireframe && edge == 0 {
            x = x.max(xlimit);
        } else if can_fast_modulate && (!aa_enabled || edge == 0) {
            let span = FastSpan {
                y_off,
                zl,
                zr,
                z_base,
                z_step,
                z_asc,
                rl,
                rr,
                gl,
                gr,
                bl,
                br,
                sl,
                sr,
                tl,
                tr,
                polyattr,
                polyalpha,
                update_trans_depth: (polygon.attr & (1 << 11)) != 0,
                alpha_ref: u32::from(gpu3d.render_alpha_ref),
                depth_mode,
                tex,
            };
            self.dispatch_fast_span(gpu3d, vram, &mut interp_x, &span, x, xlimit, edge);
            x = x.max(xlimit);
        } else {
            while x < xlimit {
                let mut pixeladdr = y_off + x as usize;
                let mut dstattr = self.attr_buffer[pixeladdr];
                if polygon.is_shadow {
                    let stencil = self.stencil_buffer[stencil_base + x as usize];
                    if stencil == 0 {
                        x += 1;
                        continue;
                    }
                    if (stencil & 0x1) == 0 {
                        pixeladdr += BUFFER_SIZE;
                    }
                    if (stencil & 0x2) == 0 {
                        dstattr &= !0xF;
                    }
                }

                interp_x.set_x_for_depth(x);
                let z = interp_x.interpolate_z_fast(zl, zr, z_base, z_step, z_asc);
                if !depth_test(depth_mode, self.depth_buffer[pixeladdr] as i32, z, dstattr) {
                    if (dstattr & 0xF) == 0 || pixeladdr >= BUFFER_SIZE {
                        x += 1;
                        continue;
                    }
                    pixeladdr += BUFFER_SIZE;
                    dstattr = self.attr_buffer[pixeladdr];
                    if !depth_test(depth_mode, self.depth_buffer[pixeladdr] as i32, z, dstattr) {
                        x += 1;
                        continue;
                    }
                }

                interp_x.compute_yfactor_deferred();
                let vr = (interp_x.interpolate(rl, rr) >> 3) as u8;
                let vg = (interp_x.interpolate(gl, gr) >> 3) as u8;
                let vb = (interp_x.interpolate(bl, br) >> 3) as u8;
                let (s, t) = if tex.fmt != 0 {
                    (interp_x.interpolate(sl, sr) as i16, interp_x.interpolate(tl, tr) as i16)
                } else {
                    (0, 0)
                };

                let color = Self::render_pixel(gpu3d, vram, polygon, &tex, vr, vg, vb, s, t);
                let alpha = (color >> 24) as u8;
                if alpha <= gpu3d.render_alpha_ref {
                    x += 1;
                    continue;
                }

                if alpha == 31 {
                    let mut attr = polyattr | edge;
                    if aa_enabled && (attr & 0xF) != 0 {
                        attr |= 0x1F << 8;
                        if pixeladdr < BUFFER_SIZE {
                            self.color_buffer[pixeladdr + BUFFER_SIZE] =
                                self.color_buffer[pixeladdr];
                            self.depth_buffer[pixeladdr + BUFFER_SIZE] =
                                self.depth_buffer[pixeladdr];
                            self.attr_buffer[pixeladdr + BUFFER_SIZE] = self.attr_buffer[pixeladdr];
                        }
                    }
                    self.depth_buffer[pixeladdr] = z as u32;
                    self.color_buffer[pixeladdr] = color;
                    self.attr_buffer[pixeladdr] = attr;
                } else {
                    let zw = if (polygon.attr & (1 << 11)) != 0 { Some(z as u32) } else { None };
                    self.plot_translucent_pixel(
                        gpu3d,
                        pixeladdr,
                        color,
                        zw,
                        polyattr,
                        polygon.is_shadow,
                    );
                    if (dstattr & 0xF) != 0 && pixeladdr < BUFFER_SIZE {
                        self.plot_translucent_pixel(
                            gpu3d,
                            pixeladdr + BUFFER_SIZE,
                            color,
                            zw,
                            polyattr,
                            polygon.is_shadow,
                        );
                    }
                }
                x += 1;
            }
        }

        // Part 3: right edge
        let edge = yedge | 0x2;
        let xlimit = (xend + 1).min(256);
        xcov = if r_edgecov < 0 {
            let v = (r_edgecov >> 12) & 0x3FF;
            if v == 0x3FF { 0 } else { v }
        } else {
            0
        };

        if r_filledge {
            while x < xlimit {
                let mut pixeladdr = y_off + x as usize;
                let mut dstattr = self.attr_buffer[pixeladdr];
                if polygon.is_shadow {
                    let stencil = self.stencil_buffer[stencil_base + x as usize];
                    if stencil == 0 {
                        x += 1;
                        continue;
                    }
                    if (stencil & 0x1) == 0 {
                        pixeladdr += BUFFER_SIZE;
                    }
                    if (stencil & 0x2) == 0 {
                        dstattr &= !0xF;
                    }
                }

                interp_x.set_x_for_depth(x);
                let z = interp_x.interpolate_z_fast(zl, zr, z_base, z_step, z_asc);
                if !depth_test(depth_mode, self.depth_buffer[pixeladdr] as i32, z, dstattr) {
                    if (dstattr & 0xF) == 0 || pixeladdr >= BUFFER_SIZE {
                        x += 1;
                        continue;
                    }
                    pixeladdr += BUFFER_SIZE;
                    dstattr = self.attr_buffer[pixeladdr];
                    if !depth_test(depth_mode, self.depth_buffer[pixeladdr] as i32, z, dstattr) {
                        x += 1;
                        continue;
                    }
                }

                interp_x.compute_yfactor_deferred();
                let vr = (interp_x.interpolate(rl, rr) >> 3) as u8;
                let vg = (interp_x.interpolate(gl, gr) >> 3) as u8;
                let vb = (interp_x.interpolate(bl, br) >> 3) as u8;
                let (s, t) = if tex.fmt != 0 {
                    (interp_x.interpolate(sl, sr) as i16, interp_x.interpolate(tl, tr) as i16)
                } else {
                    (0, 0)
                };

                let color = Self::render_pixel(gpu3d, vram, polygon, &tex, vr, vg, vb, s, t);
                let alpha = (color >> 24) as u8;
                if alpha <= gpu3d.render_alpha_ref {
                    x += 1;
                    continue;
                }

                if alpha == 31 {
                    let mut attr = polyattr | edge;
                    if aa_enabled {
                        let cov = if r_edgecov < 0 {
                            let c = (0x1F - (xcov >> 5)).max(0);
                            xcov += r_edgecov & 0x3FF;
                            c as u32
                        } else {
                            r_edgecov as u32
                        };
                        attr |= cov << 8;
                        if pixeladdr < BUFFER_SIZE {
                            self.color_buffer[pixeladdr + BUFFER_SIZE] =
                                self.color_buffer[pixeladdr];
                            self.depth_buffer[pixeladdr + BUFFER_SIZE] =
                                self.depth_buffer[pixeladdr];
                            self.attr_buffer[pixeladdr + BUFFER_SIZE] = self.attr_buffer[pixeladdr];
                        }
                    }
                    self.depth_buffer[pixeladdr] = z as u32;
                    self.color_buffer[pixeladdr] = color;
                    self.attr_buffer[pixeladdr] = attr;
                } else {
                    let zw = if (polygon.attr & (1 << 11)) != 0 { Some(z as u32) } else { None };
                    self.plot_translucent_pixel(
                        gpu3d,
                        pixeladdr,
                        color,
                        zw,
                        polyattr,
                        polygon.is_shadow,
                    );
                    if (dstattr & 0xF) != 0 && pixeladdr < BUFFER_SIZE {
                        self.plot_translucent_pixel(
                            gpu3d,
                            pixeladdr + BUFFER_SIZE,
                            color,
                            zw,
                            polyattr,
                            polygon.is_shadow,
                        );
                    }
                }
                x += 1;
            }
        }

        rp.xl = rp.slope_l.step();
        rp.xr = rp.slope_r.step();
        self.polygon_list[rp_idx] = rp;
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn dispatch_fast_span(
        &mut self,
        gpu3d: &Gpu3d,
        vram: &Vram,
        interp_x: &mut Interpolator<0>,
        span: &FastSpan,
        x_start: i32,
        x_end: i32,
        edge: u32,
    ) {
        if x_start >= x_end {
            return;
        }
        match span.tex.fmt {
            0 => self.raster_span_fast::<0>(gpu3d, vram, interp_x, span, x_start, x_end, edge),
            1 => self.raster_span_fast::<1>(gpu3d, vram, interp_x, span, x_start, x_end, edge),
            2 => self.raster_span_fast::<2>(gpu3d, vram, interp_x, span, x_start, x_end, edge),
            3 => self.raster_span_fast::<3>(gpu3d, vram, interp_x, span, x_start, x_end, edge),
            4 => self.raster_span_fast::<4>(gpu3d, vram, interp_x, span, x_start, x_end, edge),
            5 => self.raster_span_fast::<5>(gpu3d, vram, interp_x, span, x_start, x_end, edge),
            6 => self.raster_span_fast::<6>(gpu3d, vram, interp_x, span, x_start, x_end, edge),
            _ => self.raster_span_fast::<7>(gpu3d, vram, interp_x, span, x_start, x_end, edge),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn raster_span_fast<const TEX_FMT: u8>(
        &mut self,
        gpu3d: &Gpu3d,
        vram: &Vram,
        interp_x: &mut Interpolator<0>,
        span: &FastSpan,
        x_start: i32,
        x_end: i32,
        edge: u32,
    ) {
        if TEX_FMT == 0 && span.polyalpha <= span.alpha_ref {
            return;
        }
        let flat_color = span.rl == span.rr && span.gl == span.gr && span.bl == span.br;
        let flat_vr = u32::from((span.rl >> 3) as u8);
        let flat_vg = u32::from((span.gl >> 3) as u8);
        let flat_vb = u32::from((span.bl >> 3) as u8);
        let flat_white = flat_color && flat_vr == 63 && flat_vg == 63 && flat_vb == 63;
        let flat_untex_color = flat_vr | (flat_vg << 8) | (flat_vb << 16) | (span.polyalpha << 24);
        let attr_opaque = span.polyattr | edge;
        let mut x = x_start;

        while x < x_end {
            let mut pixeladdr = span.y_off + x as usize;
            let mut dstattr = self.attr_buffer[pixeladdr];

            interp_x.set_x_for_depth(x);
            let z =
                interp_x.interpolate_z_fast(span.zl, span.zr, span.z_base, span.z_step, span.z_asc);
            if !depth_test(span.depth_mode, self.depth_buffer[pixeladdr] as i32, z, dstattr) {
                if (dstattr & 0xF) == 0 || pixeladdr >= BUFFER_SIZE {
                    x += 1;
                    continue;
                }
                pixeladdr += BUFFER_SIZE;
                dstattr = self.attr_buffer[pixeladdr];
                if !depth_test(span.depth_mode, self.depth_buffer[pixeladdr] as i32, z, dstattr) {
                    x += 1;
                    continue;
                }
            }

            if !flat_color || TEX_FMT != 0 {
                interp_x.compute_yfactor_deferred();
            }

            let (color, a) = if TEX_FMT == 0 {
                if flat_color {
                    (flat_untex_color, span.polyalpha)
                } else {
                    let vr = u32::from((interp_x.interpolate(span.rl, span.rr) >> 3) as u8);
                    let vg = u32::from((interp_x.interpolate(span.gl, span.gr) >> 3) as u8);
                    let vb = u32::from((interp_x.interpolate(span.bl, span.br) >> 3) as u8);
                    (vr | (vg << 8) | (vb << 16) | (span.polyalpha << 24), span.polyalpha)
                }
            } else {
                let s = interp_x.interpolate(span.sl, span.sr) as i16;
                let t = interp_x.interpolate(span.tl, span.tr) as i16;
                let (tcolor, talpha) = span.tex.sample_fmt::<TEX_FMT>(vram, s, t);
                let a = if span.polyalpha == 31 {
                    u32::from(talpha)
                } else {
                    ((u32::from(talpha) + 1) * (span.polyalpha + 1) - 1) >> 5
                };
                if a <= span.alpha_ref {
                    x += 1;
                    continue;
                }
                let tr = C5TO6[(tcolor & 0x1F) as usize];
                let tg = C5TO6[((tcolor >> 5) & 0x1F) as usize];
                let tb = C5TO6[((tcolor >> 10) & 0x1F) as usize];
                let (r, g, b) = if flat_white {
                    (tr, tg, tb)
                } else if flat_color {
                    (
                        ((tr + 1) * (flat_vr + 1) - 1) >> 6,
                        ((tg + 1) * (flat_vg + 1) - 1) >> 6,
                        ((tb + 1) * (flat_vb + 1) - 1) >> 6,
                    )
                } else {
                    let vr = u32::from((interp_x.interpolate(span.rl, span.rr) >> 3) as u8);
                    let vg = u32::from((interp_x.interpolate(span.gl, span.gr) >> 3) as u8);
                    let vb = u32::from((interp_x.interpolate(span.bl, span.br) >> 3) as u8);
                    (
                        ((tr + 1) * (vr + 1) - 1) >> 6,
                        ((tg + 1) * (vg + 1) - 1) >> 6,
                        ((tb + 1) * (vb + 1) - 1) >> 6,
                    )
                };
                (r | (g << 8) | (b << 16) | (a << 24), a)
            };

            if a == 31 {
                self.depth_buffer[pixeladdr] = z as u32;
                self.color_buffer[pixeladdr] = color;
                self.attr_buffer[pixeladdr] = attr_opaque;
            } else {
                let zw = if span.update_trans_depth { Some(z as u32) } else { None };
                self.plot_translucent_pixel(gpu3d, pixeladdr, color, zw, span.polyattr, false);
                if (dstattr & 0xF) != 0 && pixeladdr < BUFFER_SIZE {
                    self.plot_translucent_pixel(
                        gpu3d,
                        pixeladdr + BUFFER_SIZE,
                        color,
                        zw,
                        span.polyattr,
                        false,
                    );
                }
            }
            x += 1;
        }
    }

    fn render_scanline(&mut self, gpu3d: &Gpu3d, vram: &Vram, y: i32) {
        let y16 = y as i16;
        let head = self.y_bucket_head[y as usize];
        if head == BUCKET_NONE {
            let mut out = 0usize;
            for idx_pos in 0..self.active_len {
                let pi = self.active_polys[idx_pos];
                let b = self.poly_bounds[pi as usize];
                if y16 < b.y_bottom {
                    self.active_polys[out] = pi;
                    out += 1;
                }
            }
            self.active_len = out;
        } else {
            let mut a = 0usize;
            let a_len = self.active_len;
            let mut b_cur = head;
            let mut out = 0usize;
            while a < a_len && b_cur != BUCKET_NONE {
                let pa = self.active_polys[a];
                if y16 >= self.poly_bounds[pa as usize].y_bottom {
                    a += 1;
                    continue;
                }
                if pa < b_cur {
                    self.active_scratch[out] = pa;
                    out += 1;
                    a += 1;
                } else {
                    self.active_scratch[out] = b_cur;
                    out += 1;
                    b_cur = self.y_bucket_next[b_cur as usize];
                }
            }
            while a < a_len {
                let pa = self.active_polys[a];
                if y16 < self.poly_bounds[pa as usize].y_bottom {
                    self.active_scratch[out] = pa;
                    out += 1;
                }
                a += 1;
            }
            while b_cur != BUCKET_NONE {
                self.active_scratch[out] = b_cur;
                out += 1;
                b_cur = self.y_bucket_next[b_cur as usize];
            }
            core::mem::swap(&mut self.active_polys, &mut self.active_scratch);
            self.active_len = out;
        }

        for idx_pos in 0..self.active_len {
            let i = self.active_polys[idx_pos] as usize;
            if self.poly_bounds[i].is_shadow_mask {
                self.render_shadow_mask_scanline(gpu3d, i, y);
            } else {
                self.render_polygon_scanline(gpu3d, vram, i, y);
            }
        }
    }

    fn calculate_fog_density(&self, gpu3d: &Gpu3d, pixeladdr: usize) -> u32 {
        let mut z = self.depth_buffer[pixeladdr];
        let (densityid, densityfrac) = if z < gpu3d.render_fog_offset {
            (0usize, 0u32)
        } else {
            z -= gpu3d.render_fog_offset;
            z = (z >> 2).wrapping_shl(gpu3d.render_fog_shift);
            let id = (z >> 17) as usize;
            if id >= 32 { (32, 0) } else { (id, z & 0x1_FFFF) }
        };

        let mut density = ((u32::from(gpu3d.render_fog_density_table[densityid])
            * (0x2_0000 - densityfrac))
            + (u32::from(gpu3d.render_fog_density_table[densityid + 1]) * densityfrac))
            >> 17;
        if density >= 127 {
            density = 128;
        }
        density
    }

    fn scanline_final_pass(&mut self, gpu3d: &Gpu3d, y: usize) {
        let y_off = FIRST_PIXEL_OFFSET + y * SCANLINE_WIDTH;

        if (gpu3d.render_disp_cnt & (1 << 5)) != 0 {
            for x in 0..256 {
                let pixeladdr = y_off + x;
                let attr = self.attr_buffer[pixeladdr];
                if (attr & 0xF) == 0 {
                    continue;
                }
                let polyid = attr >> 24;
                let z = self.depth_buffer[pixeladdr];

                if ((polyid != (self.attr_buffer[pixeladdr - 1] >> 24))
                    && (z < self.depth_buffer[pixeladdr - 1]))
                    || ((polyid != (self.attr_buffer[pixeladdr + 1] >> 24))
                        && (z < self.depth_buffer[pixeladdr + 1]))
                    || ((polyid != (self.attr_buffer[pixeladdr - SCANLINE_WIDTH] >> 24))
                        && (z < self.depth_buffer[pixeladdr - SCANLINE_WIDTH]))
                    || ((polyid != (self.attr_buffer[pixeladdr + SCANLINE_WIDTH] >> 24))
                        && (z < self.depth_buffer[pixeladdr + SCANLINE_WIDTH]))
                {
                    let edgecolor = gpu3d.render_edge_table[(polyid >> 3) as usize];
                    let mut edge_r = u32::from((edgecolor << 1) & 0x3E);
                    if edge_r != 0 {
                        edge_r += 1;
                    }
                    let mut edge_g = u32::from((edgecolor >> 4) & 0x3E);
                    if edge_g != 0 {
                        edge_g += 1;
                    }
                    let mut edge_b = u32::from((edgecolor >> 9) & 0x3E);
                    if edge_b != 0 {
                        edge_b += 1;
                    }
                    self.color_buffer[pixeladdr] = edge_r
                        | (edge_g << 8)
                        | (edge_b << 16)
                        | (self.color_buffer[pixeladdr] & 0xFF00_0000);
                    self.attr_buffer[pixeladdr] =
                        (self.attr_buffer[pixeladdr] & 0xFFFF_E0FF) | 0x0000_1000;
                }
            }
        }

        if (gpu3d.render_disp_cnt & (1 << 7)) != 0 {
            let fogcolor = (gpu3d.render_disp_cnt & (1 << 6)) == 0;
            let mut fog_r = (gpu3d.render_fog_color << 1) & 0x3E;
            if fog_r != 0 {
                fog_r += 1;
            }
            let mut fog_g = (gpu3d.render_fog_color >> 4) & 0x3E;
            if fog_g != 0 {
                fog_g += 1;
            }
            let mut fog_b = (gpu3d.render_fog_color >> 9) & 0x3E;
            if fog_b != 0 {
                fog_b += 1;
            }
            let fog_a = (gpu3d.render_fog_color >> 16) & 0x1F;

            for x in 0..256 {
                let mut pixeladdr = y_off + x;
                let mut attr = self.attr_buffer[pixeladdr];
                if (attr & (1 << 15)) != 0 {
                    let density = self.calculate_fog_density(gpu3d, pixeladdr);
                    let srccolor = self.color_buffer[pixeladdr];
                    let mut src_r = srccolor & 0x3F;
                    let mut src_g = (srccolor >> 8) & 0x3F;
                    let mut src_b = (srccolor >> 16) & 0x3F;
                    let mut src_a = (srccolor >> 24) & 0x1F;
                    if fogcolor {
                        src_r = ((fog_r * density) + (src_r * (128 - density))) >> 7;
                        src_g = ((fog_g * density) + (src_g * (128 - density))) >> 7;
                        src_b = ((fog_b * density) + (src_b * (128 - density))) >> 7;
                    }
                    src_a = ((fog_a * density) + (src_a * (128 - density))) >> 7;
                    self.color_buffer[pixeladdr] =
                        src_r | (src_g << 8) | (src_b << 16) | (src_a << 24);
                }

                if (attr & 0xF) == 0 {
                    continue;
                }
                pixeladdr += BUFFER_SIZE;
                attr = self.attr_buffer[pixeladdr];
                if (attr & (1 << 15)) == 0 {
                    continue;
                }
                let density = self.calculate_fog_density(gpu3d, pixeladdr);
                let srccolor = self.color_buffer[pixeladdr];
                let mut src_r = srccolor & 0x3F;
                let mut src_g = (srccolor >> 8) & 0x3F;
                let mut src_b = (srccolor >> 16) & 0x3F;
                let mut src_a = (srccolor >> 24) & 0x1F;
                if fogcolor {
                    src_r = ((fog_r * density) + (src_r * (128 - density))) >> 7;
                    src_g = ((fog_g * density) + (src_g * (128 - density))) >> 7;
                    src_b = ((fog_b * density) + (src_b * (128 - density))) >> 7;
                }
                src_a = ((fog_a * density) + (src_a * (128 - density))) >> 7;
                self.color_buffer[pixeladdr] = src_r | (src_g << 8) | (src_b << 16) | (src_a << 24);
            }
        }

        if (gpu3d.render_disp_cnt & (1 << 4)) != 0 {
            for x in 0..256 {
                let pixeladdr = y_off + x;
                let attr = self.attr_buffer[pixeladdr];
                if (attr & 0xF) == 0 {
                    continue;
                }
                let mut coverage = (attr >> 8) & 0x1F;
                if coverage == 0x1F {
                    continue;
                }
                if coverage == 0 {
                    self.color_buffer[pixeladdr] = self.color_buffer[pixeladdr + BUFFER_SIZE];
                    continue;
                }
                let topcolor = self.color_buffer[pixeladdr];
                let mut top_r = topcolor & 0x3F;
                let mut top_g = (topcolor >> 8) & 0x3F;
                let mut top_b = (topcolor >> 16) & 0x3F;
                let mut top_a = (topcolor >> 24) & 0x1F;

                let botcolor = self.color_buffer[pixeladdr + BUFFER_SIZE];
                let bot_r = botcolor & 0x3F;
                let bot_g = (botcolor >> 8) & 0x3F;
                let bot_b = (botcolor >> 16) & 0x3F;
                let bot_a = (botcolor >> 24) & 0x1F;

                coverage += 1;
                if bot_a > 0 {
                    top_r = ((top_r * coverage) + (bot_r * (32 - coverage))) >> 5;
                    top_g = ((top_g * coverage) + (bot_g * (32 - coverage))) >> 5;
                    top_b = ((top_b * coverage) + (bot_b * (32 - coverage))) >> 5;
                }
                top_a = ((top_a * coverage) + (bot_a * (32 - coverage))) >> 5;
                self.color_buffer[pixeladdr] = top_r | (top_g << 8) | (top_b << 16) | (top_a << 24);
            }
        }
    }

    fn clear_buffers(&mut self, gpu3d: &Gpu3d, vram: &Vram) {
        let clearz = ((gpu3d.render_clear_attr2 & 0x7FFF) * 0x200) + 0x1FF;
        let mut polyid = gpu3d.render_clear_attr1 & 0x3F00_0000;

        for x in 0..SCANLINE_WIDTH {
            self.color_buffer[x] = 0;
            self.depth_buffer[x] = clearz;
            self.attr_buffer[x] = polyid;
        }
        for row in 1..193 {
            let x = row * SCANLINE_WIDTH;
            self.color_buffer[x] = 0;
            self.depth_buffer[x] = clearz;
            self.attr_buffer[x] = polyid;
            self.color_buffer[x + 257] = 0;
            self.depth_buffer[x + 257] = clearz;
            self.attr_buffer[x + 257] = polyid;
        }
        for x in (SCANLINE_WIDTH * 193)..(SCANLINE_WIDTH * 194) {
            self.color_buffer[x] = 0;
            self.depth_buffer[x] = clearz;
            self.attr_buffer[x] = polyid;
        }

        if (gpu3d.render_disp_cnt & (1 << 14)) != 0 {
            let mut xoff = ((gpu3d.render_clear_attr2 >> 16) & 0xFF) as u8;
            let mut yoff = ((gpu3d.render_clear_attr2 >> 24) & 0xFF) as u8;

            for row in 0..192 {
                let y = row * SCANLINE_WIDTH;
                for x in 0..256 {
                    let off = (u32::from(yoff) << 9) + (u32::from(xoff) << 1);
                    let val2 = read_tex_u16(vram, 0x4_0000 + off);
                    let val3 = read_tex_u16(vram, 0x6_0000 + off);

                    let mut r = u32::from((val2 << 1) & 0x3E);
                    if r != 0 {
                        r += 1;
                    }
                    let mut g = u32::from((val2 >> 4) & 0x3E);
                    if g != 0 {
                        g += 1;
                    }
                    let mut b = u32::from((val2 >> 9) & 0x3E);
                    if b != 0 {
                        b += 1;
                    }
                    let a = if (val2 & 0x8000) != 0 { 0x1F00_0000 } else { 0 };
                    let color = r | (g << 8) | (b << 16) | a;
                    let z = (u32::from(val3 & 0x7FFF) * 0x200) + 0x1FF;

                    let pixeladdr = FIRST_PIXEL_OFFSET + y + x;
                    self.color_buffer[pixeladdr] = color;
                    self.depth_buffer[pixeladdr] = z;
                    self.attr_buffer[pixeladdr] = polyid | u32::from(val3 & 0x8000);
                    xoff = xoff.wrapping_add(1);
                }
                yoff = yoff.wrapping_add(1);
            }
        } else {
            let mut r = (gpu3d.render_clear_attr1 << 1) & 0x3E;
            if r != 0 {
                r += 1;
            }
            let mut g = (gpu3d.render_clear_attr1 >> 4) & 0x3E;
            if g != 0 {
                g += 1;
            }
            let mut b = (gpu3d.render_clear_attr1 >> 9) & 0x3E;
            if b != 0 {
                b += 1;
            }
            let a = (gpu3d.render_clear_attr1 >> 16) & 0x1F;
            let color = r | (g << 8) | (b << 16) | (a << 24);
            polyid |= gpu3d.render_clear_attr1 & 0x8000;

            for row in 0..192 {
                let base = FIRST_PIXEL_OFFSET + row * SCANLINE_WIDTH;
                self.color_buffer[base..base + 256].fill(color);
                self.depth_buffer[base..base + 256].fill(clearz);
                self.attr_buffer[base..base + 256].fill(polyid);
            }
        }
    }

    fn render_polygons(&mut self, gpu3d: &Gpu3d, vram: &Vram) {
        self.y_bucket_head.fill(BUCKET_NONE);
        self.y_bucket_tail.fill(BUCKET_NONE);
        self.active_len = 0;

        let mut j = 0usize;
        for i in 0..gpu3d.render_num_polygons {
            let poly_idx = gpu3d.render_polygon_ram[i] as usize;
            let poly = &gpu3d.polygon_ram[poly_idx];
            if poly.degenerate || poly.y_top >= 192 || (poly.y_bottom <= 0 && poly.y_top != 0) {
                continue;
            }
            Self::setup_polygon(gpu3d, &mut self.polygon_list[j], poly_idx);
            self.poly_bounds[j] =
                PolyYBounds { y_bottom: poly.y_bottom as i16, is_shadow_mask: poly.is_shadow_mask };
            let start_y = poly.y_top.clamp(0, 191) as usize;
            let j16 = j as u16;
            self.y_bucket_next[j] = BUCKET_NONE;
            if self.y_bucket_head[start_y] == BUCKET_NONE {
                self.y_bucket_head[start_y] = j16;
                self.y_bucket_tail[start_y] = j16;
            } else {
                let tail = self.y_bucket_tail[start_y] as usize;
                self.y_bucket_next[tail] = j16;
                self.y_bucket_tail[start_y] = j16;
            }
            j += 1;
        }

        self.render_scanline(gpu3d, vram, 0);
        for y in 1..192 {
            self.render_scanline(gpu3d, vram, y as i32);
            self.scanline_final_pass(gpu3d, y - 1);
        }
        self.scanline_final_pass(gpu3d, 191);
    }
}

impl SoftRenderer3d {
    /// Copies the un-scrolled 256x192 18-bit RGB + 5-bit alpha 3D framebuffer into `out`.
    pub fn copy_frame_1x(&self, out: &mut [u32; 256 * 192]) {
        for line in 0..192 {
            let start = line * SCANLINE_WIDTH + FIRST_PIXEL_OFFSET;
            out[line * 256..(line + 1) * 256]
                .copy_from_slice(&self.color_buffer[start..start + 256]);
        }
    }
}

impl Gpu3dRenderer for SoftRenderer3d {
    fn reset(&mut self) {
        self.color_buffer.fill(0);
        self.depth_buffer.fill(0);
        self.attr_buffer.fill(0);
        self.stencil_buffer.fill(0);
        self.prev_is_shadow_mask = false;
        self.frame_identical = false;
        self.force_rerender = true;
        self.scrolled_line.fill(0);
    }

    fn render_frame(&mut self, gpu3d: &Gpu3d, vram: &mut Vram) {
        let vram_changed = vram.make_texture_coherent();
        self.frame_identical =
            !self.force_rerender && !vram_changed && gpu3d.render_frame_identical;
        self.force_rerender = false;
        if !self.frame_identical {
            self.clear_buffers(gpu3d, vram);
            self.render_polygons(gpu3d, vram);
        }
    }

    fn finish_rendering(&mut self, _gpu3d: &Gpu3d) {}

    fn restart_frame(&mut self) {
        self.force_rerender = true;
    }

    fn get_line(&mut self, gpu3d: &Gpu3d, line: usize) -> &[u32; 256] {
        if gpu3d.abort_frame || line >= 192 {
            self.scrolled_line.fill(0);
            return &self.scrolled_line;
        }

        let start = line * SCANLINE_WIDTH + FIRST_PIXEL_OFFSET;
        let xpos = usize::from(gpu3d.render_x_pos);
        if xpos == 0 {
            return self.color_buffer[start..start + 256].try_into().unwrap();
        }

        if (xpos & 0x100) != 0 {
            let pad = 512 - xpos;
            self.scrolled_line[..pad].fill(0);
            let rem = 256 - pad;
            self.scrolled_line[pad..256].copy_from_slice(&self.color_buffer[start..start + rem]);
        } else {
            let rem = 256 - xpos;
            self.scrolled_line[..rem]
                .copy_from_slice(&self.color_buffer[start + xpos..start + 256]);
            self.scrolled_line[rem..256].fill(0);
        }
        &self.scrolled_line
    }
}
