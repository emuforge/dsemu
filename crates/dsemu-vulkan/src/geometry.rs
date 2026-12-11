//! CPU-side packing of Nintendo DS 3D Geometry Engine state into Vulkan vertex, index,
//! polygon, and uniform buffers. 100% safe Rust with reusable pre-allocated buffers.

use dsemu_core::gpu::gpu3d::{Gpu3d, Polygon};

use crate::TextureFilter;

/// Maximum vertices that can be packed from one DS frame (`2048` polygons x up to 10 verts).
pub(crate) const MAX_GPU_VERTICES: usize = 20_480;
/// Maximum indices for triangulated polygons and wireframe/line segments.
pub(crate) const MAX_GPU_INDICES: usize = 49_152;
/// Maximum DS polygons per frame.
pub(crate) const MAX_GPU_POLYGONS: usize = 2_048;

/// Per-vertex payload uploaded to Vulkan (`#[repr(C)]`, 32 bytes, matching `poly3d.vert`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct GpuVertex {
    /// Hi-res screen coordinates `[x * 16, y * 16]`.
    pub pos_hires: [i32; 2],
    /// 24-bit DS depth (`0..=0x00FF_FFFF`).
    pub depth_24: i32,
    /// Clip-space `W` (`>= 1.0`) for perspective-correct interpolation.
    pub w_clip: f32,
    /// 9-bit RGB vertex color (`0..=511`) + polygon index in element 3.
    pub color_poly: [u16; 4],
    /// 12.4 fixed-point texture coordinates `[S, T]`.
    pub tex_coords: [i16; 2],
}

/// Per-polygon descriptor uploaded to the Polygon SSBO (`#[repr(C)]`, 16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct GpuPolygon {
    /// `POLYGON_ATTR` snapshot.
    pub attr: u32,
    /// `TEXIMAGE_PARAM` snapshot.
    pub tex_param: u32,
    /// `PLTT_BASE` snapshot.
    pub tex_palette: u32,
    /// Bit 0 = `w_buffer`, bit 1 = `wireframe`, bit 2 = `depth_equal`.
    pub flags: u32,
}

/// 3D frame uniforms (`#[repr(C)]`, std140 layout matching `clear3d`, `poly3d`, `post3d`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Uniforms3d {
    pub disp_cnt: u32,
    pub clear_attr1: u32,
    pub clear_attr2: u32,
    pub alpha_ref: u32,
    pub fog_color: u32,
    pub fog_offset: u32,
    pub fog_shift: u32,
    pub scale: u32,
    pub tex_filter: u32,
    pub pass_flags: u32,
    pub pad0: u32,
    pub pad1: u32,
    pub toon_table: [u32; 32],
    pub edge_table: [u32; 8],
    pub fog_table: [u32; 36],
}

impl Default for Uniforms3d {
    fn default() -> Self {
        Self {
            disp_cnt: 0,
            clear_attr1: 0,
            clear_attr2: 0,
            alpha_ref: 0,
            fog_color: 0,
            fog_offset: 0,
            fog_shift: 0,
            scale: 1,
            tex_filter: 0,
            pass_flags: 0,
            pad0: 0,
            pad1: 0,
            toon_table: [0; 32],
            edge_table: [0; 8],
            fog_table: [0; 36],
        }
    }
}

/// Kind of batched draw call inside the 3D render passes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BatchKind {
    /// Opaque solid triangles or wireframe/line segments.
    Opaque,
    /// Shadow mask volume (`mode == 3 && poly_id == 0`).
    ShadowMask,
    /// Shadow volume polygon (`mode == 3 && poly_id != 0`).
    ShadowPoly,
    /// Standard translucent polygon (`alpha in 1..=30` or translucent texture).
    Translucent,
}

/// One indexed draw call in Pass 1 (Opaque) or Pass 2 (Shadow + Translucent).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DrawBatch {
    pub kind: BatchKind,
    pub first_index: u32,
    pub index_count: u32,
    pub is_line: bool,
    pub depth_equal: bool,
    pub depth_write: bool,
    pub poly_id: u8,
    /// True if a new group of shadow masks begins here and stencil bit 6 must be cleared first.
    pub clear_shadow_mask: bool,
}

/// Reusable CPU-side packed geometry buffers for one DS 3D frame.
pub(crate) struct PackedFrame3d {
    pub uniforms: Uniforms3d,
    pub vertices: Vec<GpuVertex>,
    pub indices: Vec<u32>,
    pub polygons: Vec<GpuPolygon>,
    pub opaque_batches: Vec<DrawBatch>,
    pub pass2_batches: Vec<DrawBatch>,
    /// Unused translucent polygon ID (`0..=63`) used to initialize stencil bits 0..5.
    pub unused_trans_id: u8,
    /// True if clear background has `alpha == 0` (needs T-empty stencil pre-pass for translucent).
    pub clear_has_zero_alpha: bool,
    /// True if 3D rendering is enabled in `DISP3DCNT` / `POWCNT1`.
    pub clear_stencil: u8,
}

impl PackedFrame3d {
    /// Allocates reusable backing vectors up front so steady-state frames do zero allocations.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            uniforms: Uniforms3d::default(),
            vertices: Vec::with_capacity(8192),
            indices: Vec::with_capacity(16384),
            polygons: Vec::with_capacity(MAX_GPU_POLYGONS),
            opaque_batches: Vec::with_capacity(64),
            pass2_batches: Vec::with_capacity(128),
            unused_trans_id: 63,
            clear_has_zero_alpha: false,
            clear_stencil: 0xBF,
        }
    }

    /// Packs the latched 3D frame from `gpu3d` into GPU-ready buffers.
    pub(crate) fn pack(&mut self, gpu3d: &Gpu3d, scale: u32, tex_filter: TextureFilter) {
        self.vertices.clear();
        self.indices.clear();
        self.polygons.clear();
        self.opaque_batches.clear();
        self.pass2_batches.clear();

        // Populate uniforms.
        let mut toon_table = [0u32; 32];
        for (dst, &src) in toon_table.iter_mut().zip(gpu3d.render_toon_table.iter()) {
            *dst = u32::from(src);
        }
        let mut edge_table = [0u32; 8];
        for (dst, &src) in edge_table.iter_mut().zip(gpu3d.render_edge_table.iter()) {
            *dst = u32::from(src);
        }
        let mut fog_table = [0u32; 36];
        for (dst, &src) in fog_table.iter_mut().zip(gpu3d.render_fog_density_table.iter()) {
            *dst = u32::from(src);
        }

        self.uniforms = Uniforms3d {
            disp_cnt: gpu3d.render_disp_cnt,
            clear_attr1: gpu3d.render_clear_attr1,
            clear_attr2: gpu3d.render_clear_attr2,
            alpha_ref: u32::from(gpu3d.render_alpha_ref),
            fog_color: gpu3d.render_fog_color,
            fog_offset: gpu3d.render_fog_offset,
            fog_shift: gpu3d.render_fog_shift,
            scale,
            tex_filter: tex_filter.as_u32(),
            pass_flags: 0,
            pad0: 0,
            pad1: 0,
            toon_table,
            edge_table,
            fog_table,
        };

        let clear_img = (gpu3d.render_disp_cnt & (1 << 14)) != 0;
        let clear_alpha = (gpu3d.render_clear_attr1 >> 16) & 0x1F;
        self.clear_has_zero_alpha = !clear_img && clear_alpha == 0;

        let num_polys = gpu3d.render_num_polygons.min(MAX_GPU_POLYGONS);
        // Find an unused translucent polygon ID (0..=63) for stencil bits 0..5.
        let mut used_trans_mask = 0u64;
        for i in 0..num_polys {
            let poly = &gpu3d.polygon_ram[gpu3d.render_polygon_ram[i] as usize];
            if !poly.degenerate && poly.translucent && !poly.is_shadow_mask && !poly.is_shadow {
                let pid = (poly.attr >> 24) & 0x3F;
                used_trans_mask |= 1u64 << pid;
            }
        }
        self.unused_trans_id = (!used_trans_mask).trailing_zeros().min(63) as u8;
        self.clear_stencil =
            (if self.clear_has_zero_alpha { 0x00 } else { 0x80 }) | self.unused_trans_id;

        // First collect opaque polygons (non-translucent, non-shadow) so Pass 1 renders all opaque geometry.
        let mut prev_is_shadow_mask = false;
        let mut any_shadow_mask_drawn = false;

        // Pass 1: Opaque polygons (excluding shadow masks and shadow volumes).
        for i in 0..num_polys {
            let poly = &gpu3d.polygon_ram[gpu3d.render_polygon_ram[i] as usize];
            if poly.degenerate || poly.translucent || poly.is_shadow_mask || poly.is_shadow {
                continue;
            }
            self.emit_polygon(gpu3d, poly, BatchKind::Opaque, false);
        }

        // Pass 2: Shadow masks, shadow polygons, and translucent polygons in hardware order.
        for i in 0..num_polys {
            let poly = &gpu3d.polygon_ram[gpu3d.render_polygon_ram[i] as usize];
            if poly.degenerate {
                continue;
            }
            if poly.is_shadow_mask {
                let clear_mask = any_shadow_mask_drawn && !prev_is_shadow_mask;
                self.emit_polygon(gpu3d, poly, BatchKind::ShadowMask, clear_mask);
                prev_is_shadow_mask = true;
                any_shadow_mask_drawn = true;
            } else if poly.is_shadow {
                prev_is_shadow_mask = false;
                self.emit_polygon(gpu3d, poly, BatchKind::ShadowPoly, false);
            } else if poly.translucent {
                prev_is_shadow_mask = false;
                self.emit_polygon(gpu3d, poly, BatchKind::Translucent, false);
            }
        }
    }

    fn emit_polygon(
        &mut self,
        gpu3d: &Gpu3d,
        poly: &Polygon,
        kind: BatchKind,
        clear_shadow_mask: bool,
    ) {
        let nverts = (poly.num_vertices as usize).min(10);
        if nverts < 2 {
            return;
        }
        let polyalpha = (poly.attr >> 16) & 0x1F;
        let wireframe = polyalpha == 0 && !poly.is_shadow_mask;
        let is_line = wireframe || poly.poly_type == 1 || nverts == 2;
        if !is_line && nverts < 3 {
            return;
        }

        let poly_idx = self.polygons.len();
        if poly_idx >= MAX_GPU_POLYGONS || self.vertices.len() + nverts > MAX_GPU_VERTICES {
            return;
        }
        let needed_indices = if is_line { nverts * 2 } else { (nverts - 2) * 3 };
        if self.indices.len() + needed_indices > MAX_GPU_INDICES {
            return;
        }

        let depth_equal = (poly.attr & (1 << 14)) != 0;
        let flags =
            u32::from(poly.w_buffer) | (u32::from(wireframe) << 1) | (u32::from(depth_equal) << 2);

        self.polygons.push(GpuPolygon {
            attr: poly.attr,
            tex_param: poly.tex_param,
            tex_palette: poly.tex_palette,
            flags,
        });

        let base_vtx = self.vertices.len() as u32;
        for v in 0..nverts {
            let vtx = &gpu3d.vertex_ram[poly.vertices[v] as usize];
            let w_clip = (poly.final_w[v] as f32).max(1.0);
            self.vertices.push(GpuVertex {
                pos_hires: vtx.hires_position,
                depth_24: poly.final_z[v],
                w_clip,
                color_poly: [
                    vtx.final_color[0].clamp(0, 511) as u16,
                    vtx.final_color[1].clamp(0, 511) as u16,
                    vtx.final_color[2].clamp(0, 511) as u16,
                    poly_idx as u16,
                ],
                tex_coords: vtx.tex_coords,
            });
        }

        let first_index = self.indices.len() as u32;
        if is_line {
            if nverts == 2 {
                self.indices.push(base_vtx);
                self.indices.push(base_vtx + 1);
            } else {
                for v in 0..nverts {
                    self.indices.push(base_vtx + v as u32);
                    self.indices.push(base_vtx + ((v + 1) % nverts) as u32);
                }
            }
        } else {
            for v in 1..(nverts - 1) {
                self.indices.push(base_vtx);
                self.indices.push(base_vtx + v as u32);
                self.indices.push(base_vtx + (v + 1) as u32);
            }
        }
        let index_count = self.indices.len() as u32 - first_index;

        let depth_write = match kind {
            BatchKind::Opaque => true,
            BatchKind::ShadowMask => false,
            BatchKind::ShadowPoly | BatchKind::Translucent => (poly.attr & (1 << 11)) != 0,
        };
        let poly_id = ((poly.attr >> 24) & 0x3F) as u8;

        let target = match kind {
            BatchKind::Opaque => &mut self.opaque_batches,
            _ => &mut self.pass2_batches,
        };

        // Coalesce consecutive batches with identical pipeline & stencil state!
        let can_merge = !clear_shadow_mask
            && target.last().is_some_and(|prev| {
                prev.kind == kind
                    && prev.is_line == is_line
                    && prev.depth_equal == depth_equal
                    && prev.depth_write == depth_write
                    && (kind == BatchKind::Opaque
                        || kind == BatchKind::ShadowMask
                        || prev.poly_id == poly_id)
                    && prev.first_index + prev.index_count == first_index
            });

        if can_merge {
            if let Some(prev) = target.last_mut() {
                prev.index_count += index_count;
            }
        } else {
            target.push(DrawBatch {
                kind,
                first_index,
                index_count,
                is_line,
                depth_equal,
                depth_write,
                poly_id,
                clear_shadow_mask,
            });
        }
    }
}
